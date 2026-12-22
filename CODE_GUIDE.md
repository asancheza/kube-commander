# Kube Commander: code guide

This guide explains how the project works, where each responsibility lives, and how to extend it without bypassing its safeguards. Read [README.md](README.md) for installation and shortcuts, and [ARCHITECTURE.md](ARCHITECTURE.md) for additional implementation details.

## 1. The big picture

Kube Commander is one Rust executable with two frontends: a keyboard-driven Ratatui terminal interface and a localhost web interface served by Axum. Both use the same resource models and `kubectl` backend. It is an interactive client, not a Kubernetes controller, operator, or hosted dashboard.

The project deliberately delegates Kubernetes authentication to the installed `kubectl`. Kubeconfig merging, certificate handling, and credential plugins remain kubectl's responsibility. The application does not implement a separate Kubernetes authentication stack or store copies of credentials.

```mermaid
flowchart TD
    Entry["main.rs: CLI and configuration"] --> TUI["app.rs: TUI state"]
    Entry --> Web["web.rs: Axum server"]
    TUI --> Worker["backend.rs: worker thread"]
    Worker --> Backend["backend.rs: shared operations"]
    Web --> Backend
    Backend --> Kubectl["kubectl and credential plugins"]
    Kubectl --> Kubernetes["Kubernetes API and Metrics Server"]
    Backend --> Prometheus["prometheus.rs: optional HTTP queries"]
    Worker --> Results["Replies, progress, pages, partial snapshots"]
    Results --> TUI
    TUI --> Render["ui.rs: Ratatui rendering"]
    TUI --> PTY["ssh_terminal.rs: local and SSH terminals"]
    Web --> Browser["web/: browser interface"]
```

The local/SSH terminal is a separate execution path. Commands typed there do not pass through the application's guarded Kubernetes action API.

## 2. Source map

| File | Main responsibility |
|---|---|
| [`src/main.rs`](src/main.rs) | Parse CLI arguments, choose TUI or web mode, restore the terminal, and run the TUI event loop. |
| [`src/config.rs`](src/config.rs) | Share default private config locations and exact/anchored wildcard context matching. |
| [`src/links.rs`](src/links.rs) | Load personal/context bookmarks, validate browser URLs, and launch a desktop opener in a separate worker. |
| [`src/model.rs`](src/model.rs) | Define resource kinds and normalized resources; parse Kubernetes JSON and provide synthetic demo objects. |
| [`src/backend.rs`](src/backend.rs) | Define requests/replies, run the worker, execute kubectl, paginate lists, and enforce operation preconditions. |
| [`src/app.rs`](src/app.rs) | Own TUI state, navigation, filters, selection, caches, dialogs, confirmations, and terminal tabs. |
| [`src/ui.rs`](src/ui.rs) | Render the TUI: cards, tables, inspector, charts, dialogs, styled JSON, and terminal cells. |
| [`src/theme.rs`](src/theme.rs) | Provide selectable UI palettes and translate widget swatches without changing embedded terminal output. |
| [`src/views.rs`](src/views.rs) | Validate optional YAML table-column layouts and extract built-in/JSON Pointer values from loaded resources and metric rows. |
| [`src/command_log.rs`](src/command_log.rs) | Keep a bounded, shared in-memory command lifecycle history with redacted previews. |
| [`src/inspector.rs`](src/inspector.rs) | Produce readable sections from resource JSON without additional API calls. |
| [`src/components.rs`](src/components.rs) | Match known infrastructure components against already scanned pods and retain bounded evidence. |
| [`src/argo.rs`](src/argo.rs) | Normalize Argo objects and model independent discovery/list source outcomes. |
| [`src/custom.rs`](src/custom.rs) | Validate API descriptors, select served CRD versions, and normalize generic Explorer resources. |
| [`src/relations.rs`](src/relations.rs) | Build on-demand relationship reports from UID ownership, assignment, binding, and explicitly labelled associations. |
| [`src/network.rs`](src/network.rs) | Discover supported network API families, combine scoped inventories, and summarize configured hostnames and component evidence. |
| [`src/repos.rs`](src/repos.rs) | Discover local repositories, validate file boundaries, and execute explicitly confirmed file/Git/PR actions. |
| [`src/logstream.rs`](src/logstream.rs) | Run live `kubectl logs --follow` streams into a bounded buffer, and hold the filter/search/pause state of the log viewer. |
| [`src/sessions.rs`](src/sessions.rs) | Validate exec/port-forward/utility-pod forms, verify existing targets, and construct directly executed kubectl arguments. |
| [`src/operations.rs`](src/operations.rs) | Review and build guarded Deployment scale and CronJob suspend/trigger operations. |
| [`src/quota.rs`](src/quota.rs) | Validate quota limits, generate reviews, and implement the structured TUI quota editor. |
| [`src/metrics.rs`](src/metrics.rs) | Model availability, parse Kubernetes quantities, aggregate live metrics, and represent Overview data. |
| [`src/prometheus.rs`](src/prometheus.rs) | Validate optional provider configuration, build PromQL, and fetch historical time series. |
| [`src/ssh.rs`](src/ssh.rs) | Load private context-specific routes and build validated SSH/Teleport plans. |
| [`src/ssh_terminal.rs`](src/ssh_terminal.rs) | Manage PTYs, terminal emulation, input/output workers, resizing, local context overlays, and cleanup. |
| [`src/clipboard.rs`](src/clipboard.rs) | Copy text asynchronously while retaining clipboard ownership where required. |
| [`src/web.rs`](src/web.rs) | Serve embedded assets and adapt validated HTTP requests to the shared backend. |
| [`web/app.js`](web/app.js) | Manage browser state, render resources, and submit API requests. |
| [`web/index.html`](web/index.html), [`web/app.css`](web/app.css) | Define the browser layout and styling. |

`Cargo.toml` declares dependencies; `Cargo.lock` records their resolved versions. The application is currently organized as a binary crate with modules declared in `main.rs`.

## 3. The central data types

`Kind` identifies a supported resource family: Nodes, Pods, Deployments, Namespaces, ResourceQuotas, the combined Argo inventory, or the TUI Explorer. Overview and Metrics are application views rather than additional Kubernetes resource kinds. Argo uses a dedicated fetch path because it combines three custom resource types. Explorer uses a separate validated `custom::Type` descriptor for group, served version, plural, kind, and scope; its placeholder `Kind` identifier is never used as a Kubernetes API resource. Explorer inventories are streamed progressively and are excluded from the fixed-kind cache to avoid mixing API types.

`Resource` contains the fields needed by lists and actions: `name`, optional `namespace`, `uid`, a normalized `status`, a short `summary`, and the original JSON in `raw`. Keeping `raw` allows detailed inspection without requesting the same object again. The UID distinguishes an object from a different object later created with the same name.

The TUI Network inventory has a dedicated request and combines discovered namespace-scoped API types. `network::inventory` preserves independent source failures and configured-hostname summaries. `relations::report` traces recorded route backends on request, caching scoped lists for that report and checking endpoint Pod UIDs. Neither the Network placeholder kind nor its request is used as a Kubernetes resource path; DNS resolution and effective gateway authorization are not inferred.

`Target` contains an explicit kubeconfig `context` and an optional namespace. No namespace means an all-namespaces workload listing; it does not mean that Kubernetes has an all-namespaces default for interactive shell commands.

`Request` describes an operation, such as `Fetch`, `Overview`, `Logs`, `Mutate`, or `UpdateQuota`. `Response` describes the result, while `Reply` carries both the response and captured warnings. The worker sends errors through `Result<Reply>` rather than pretending a failed query returned an empty successful list.

`Availability<T>` distinguishes loading, partial results, available data, and unavailable data with a reason. This matters for metrics and large scans: a missing measurement is not zero, and one downloaded page is not the whole cluster.

## 4. Startup and the TUI event loop

`main.rs` parses options with Clap. Web mode starts a Tokio runtime and calls the web server. TUI mode checks that stdin/stdout are terminals, enables raw mode, enters the alternate screen, creates the worker, and initializes `App`.

A drop guard restores the host terminal on normal return and errors; a panic hook also attempts restoration. The main loop polls application results, prepares/resizes terminal sessions, draws a frame, reads keyboard events, and decides whether automatic refresh is due.

`Panes` in main.rs owns the initial App and lazily creates a second independent App/worker for F12 split mode. F11 switches input focus. Each App retains its own context, namespace, caches, filter, modal, and terminals. `ui::draw_split` confines views and active dialogs to their half; hidden right-pane state remains polled but automatic refresh pauses. Exit checks both Apps' mutation state.

Unless the user supplied `--context`, startup opens a context selector before querying a cluster. Choosing a context changes `App.target`, not the original kubeconfig's `current-context`.

`App` is the state machine. It owns the active view, resource rows, selection, namespace/context, filter text, inspector state, request status, optional modal, cached snapshots, and terminal sessions. `ui.rs` reads that state to draw widgets; rendering itself does not query Kubernetes.

Keyboard input is routed according to focus. Dialogs handle their own input. With a terminal focused, most keys go to its PTY instead of triggering resource actions. Otherwise, keys navigate resources, open dialogs, or dispatch requests. This distinction prevents a typed `d` in a shell from draining a selected node.

Shift+T opens a per-App theme modal with immediate previews, Enter to keep, and Esc to revert; `--theme` selects the startup palette. UI colors use the base semantic swatches in `theme.rs`; palette translation excludes the PTY screen rectangle and themes modal widgets separately. Ctrl+L toggles a six-row command panel carved from the body before terminal docking. Rendering and PTY sizing use the same `log_parts` layout, including in split views.

`command_log::Log` shares a watch-backed ring of 100 records between the worker and App. `Backend::run_command` records attempts before process startup and classifies their completion, cancellation, or timeout without copying output or error text into the history. Managed terminal sessions retain a log span until exit or closure; shell keystrokes are never intercepted for logging. Sensitive known options and payloads are redacted, but this is not a credential-proof audit trail; names and paths can remain visible.

Utility forms require an explicit context/namespace and `RUN` confirmation. `PrepareSession` validates the create-only plan without attempting to read a nonexistent Pod; only the later, explicitly confirmed PTY launch executes `kubectl run`. The plan supplies resource bounds, disables service-account token mounting, and adds an active deadline. `--rm` is kubectl's normal-exit cleanup request, not a guarantee that tab closure deletes the Pod object.

## 5. Following a resource read through the code

A typical Nodes refresh follows this path:

1. `App` dispatches `Request::Fetch` with the selected `Target` and `Kind::Nodes`.
2. `Worker::send` queues the request for a dedicated thread.
3. `Backend::execute` validates the request and runs the corresponding operation.
4. The backend invokes kubectl with explicit argument vectors, captures output, and parses Kubernetes JSON.
5. Initial loads publish resource pages as they arrive. The final reply identifies a completed list.
6. `App::poll` consumes progress, pages, and the final reply; it updates state and preserves selection by UID when possible.
7. The next `ui::draw` renders the new state.

The backend uses `kubectl get --raw` for paginated resource lists. A page starts at 100 objects and can shrink when it exceeds the per-response output limit. Continuation tokens remain opaque and are URL-encoded. The implementation also limits total bytes and object counts and rejects repeated tokens.

An initial partial list stays explicitly partial if a later page fails. During refresh of an existing complete list, the previous snapshot remains visible as cached until replacement. Up to four complete inactive resource lists are cached in memory by context, namespace, and kind; incomplete lists are not cached as complete.

Overview publishes intermediate snapshots after its data sources finish and while large inventories accumulate. Its progress counts completed sources, including failed sources, rather than estimating download percentage. Reads are sequential; progressive presentation is not unrestricted parallel querying.

Warning events load after nodes/node metrics and before workloads. Each page publishes the latest 20 events seen so far; later errors retain a partial sample. Repositories use their own non-deserializable worker request without a Kubernetes context. `repos::Browser` restricts file paths and exposes explicit parent navigation, and `repos::Form` requires RUN before actions. The worker runs Git/gh with direct arguments; main.rs hands text files to parsed EDITOR arguments (Vim with syntax, filetype indentation, and line/status options when absent), then restores the TUI. Explicit EDITOR settings and on-disk Vim configuration are not changed.

Read cancellation is cooperative: the UI sets a flag, and the backend checks it before queries and while supervising subprocesses. Mutations are not cancelled through this mechanism. On Unix, timed-out/cancelled kubectl process groups are terminated, including credential plugins that inherited their pipes; already submitted Kubernetes changes are not undone.

## 6. Inspection and component detection

`inspector::describe` derives readable sections from `Resource.raw`. For example, a node exposes scheduling, addresses, system details, capacity, taints, and conditions; a pod exposes placement and container states. Missing values are shown as missing rather than invented.

The JSON viewer pretty-prints the document and decorates it at render time with syntax colors, logical line numbers, and indentation guides. Those decorations are not changes to the underlying Kubernetes JSON.

`components.rs` uses a catalog of aliases to recognize likely infrastructure workloads. Signals come from pod names, selected labels, container/init-container image names, and namespaces observed on those pods. Workload evidence is stronger than a namespace-only hint, which the UI marks with `?`.

Detection includes components such as KEDA, Karpenter, Cilium, Contour, Grafana, Gatekeeper, Fluent Bit, Shredder, OpenTelemetry, Node Problem Detector, and Alertmanager. It reuses the pod scan; it does not add Helm, CRD, or separate namespace queries. Pressing `i` in Overview shows the evidence.

The Overview component panel packs whole names into multiple rows using display widths, preserving namespace-hint markers. Its height grows within the dashboard's remaining budget; an explicit `+N more` row accounts for any hidden components. Partial scans retain their label and loaded count. The existing `i` text viewer contains every component and its evidence and supports arrows, PgUp/PgDn, and Home/End without additional Kubernetes requests.

The TUI shows the StatefulSet, DaemonSet, ReplicaSet, Job, PVC and PV summaries at every terminal height, in one of three forms: a detailed Controllers/Storage row when the dashboard has room for it, a one-line strip (`STS 1/2   DS 2/2   …   Jobs 1 failed   PVC 3/4`) when it does not, and, below the dashboard's minimum height, the compact "cluster at a glance" list, which flows the summaries across the width when there are too few rows for one per line and always keeps the key hint on the last row. Counts that need attention (degraded, failed, pending, lost) are orange in every form. `DashboardCard::ALL` defines the Left/Right order across the health, controller and storage cards; every form highlights the selected label, and Enter opens the matching list. Controllers and storage reuse the explorer's built-in types, so no API discovery is needed first. `metrics::inventory_state` classifies each of these resources for both the card counts and the list status, and `Resource::healthy` (mirrored in `app.js`) decides which statuses need attention, so a card and its list agree.

These are hints, not an authoritative installation or health inventory. Namespace filtering limits the evidence, an empty namespace is not examined through pod scanning, renamed workloads can be missed, and a matching namespace alone does not prove installation. Component detection does not provide cloud credentials.

### The Argo tab uses API discovery, not pod-name guesses

Tab `8` combines Argo CD Applications and ApplicationSets with Argo Workflows. `Backend::read_argo` first reads API discovery in the selected context, checks the supported `argoproj.io/v1alpha1` API, and lists only resource types that are served. It reuses the bounded pagination engine with the custom API prefix and current namespace scope; all namespaces includes workflows outside `argocd`.

`argo::Inventory` contains rows plus one source outcome per type. An available collection with zero objects, an API that is not served, and a denied/failed read are different states. Failed discovery is an error, not absence. The TUI receives normalized pages immediately and shows per-source loading counts; it does not wait for all Applications before showing the first ones. A later page failure preserves received rows and marks them partial. The TUI source report is available with `i`; the web shows source outcomes after its atomic response completes.

Applications report sync and health independently. ApplicationSets report controller conditions and never borrow a generated application's sync status. Workflows report phase; the readable inspector includes timing, messages, template references, and a bounded step summary. Prepared commands select the real qualified type, such as `workflows.argoproj.io`, rather than the combined view identifier.

This is read-only inventory, not an Argo-server API client: it does not sync applications or submit, retry, or delete workflows. API presence does not establish controller health or a relationship between a particular Application and Workflow. Inactive Argo inventories are not cached independently of their discovery metadata.

## 7. Guarded actions and ResourceQuota editing

For a mutation of an existing Kubernetes resource, the UI asks for its exact identity and shows the context. The backend then re-reads the object and checks its UID. Namespaced actions use the selected object's namespace, including when the list is showing all namespaces. Utility-pod creation is a separate create-only session plan confirmed with RUN and Ctrl+S; repository forms also use their own RUN confirmation.

Drain intentionally avoids force, local-data deletion, and eviction bypass flags. A failed drain may still have evicted pods and cordoned the node. A rollout restart reports request acceptance, not rollout completion. The UID precheck for these operations is preventive, not an atomic transaction with the final command.

ResourceQuota editing has additional concurrency protection:

1. The editor starts from the selected quota snapshot and edits only `spec.hard`.
2. Local validation rejects duplicate keys, invalid or negative quantities, excessive input, and an empty limit map.
3. A review displays the proposed values and warns about GitOps/controller reconciliation and lower admission limits.
4. The user must confirm the exact `namespace/name`.
5. The backend re-reads the quota, verifies UID, and rejects changes to its original `spec`; status-only updates do not invalidate the edit.
6. A JSON Patch tests the fresh UID and resourceVersion before replacing/adding `spec.hard`.
7. A server dry-run must succeed before the real patch is submitted. The same preconditions protect the real patch from intervening changes.

Scopes, scope selectors, and usage are not edited. There is no force overwrite or automatic conflict retry. Lowering a quota does not evict existing pods; it can prevent new admissions. Updating a Git-managed object directly may be reverted by its controller.

## 8. Local shells, SSH, and terminal tabs

`App` keeps a bounded collection of terminal sessions and tracks the selected tab and whether keyboard focus belongs to it. `F7` opens/focuses the lower console or returns to resources; `F8` creates a local shell tab. With console focus, `Ctrl+PgUp/PgDn` switches tabs and `Ctrl+]` closes the current tab. Local, SSH, container exec, and port-forward sessions share the eight-tab limit. `F9` lists their targets and states and supports explicit stop/close.

Each `Session` has an `Origin`: a validated SSH `Plan`, the initial local `Target`, or a Kubernetes session `Plan`. A session owns its PTY, child process, bounded I/O channels, worker threads, and `vt100::Parser`. The UI renders the parser's cells rather than forwarding arbitrary escape sequences to the host terminal.

A local shell starts as `$SHELL -i`, falling back to `/bin/sh`. Before starting it, the backend reads only the selected kubeconfig context metadata. The session creates a private temporary kubeconfig overlay containing the chosen current-context, cluster/user references, and initial namespace. It merges that overlay ahead of the original kubeconfig paths through the child's `KUBECONFIG`; it does not copy cluster credentials into the overlay or rewrite the original files.

The selected namespace becomes the shell's initial default. When the application is listing all namespaces, the shell uses `default`; use `kubectl -A` explicitly for all-namespace commands. `KUBE_COMMANDER_CONTEXT` and `KUBE_COMMANDER_NAMESPACE` are also available in the shell environment.

Existing tabs retain their initial labels and environment when the resource view changes context. These labels are not a live probe of subsequent shell configuration changes. Shell startup files, explicit flags, environment changes, and commands such as `kubectl config use-context` can override the initial selection. This is a convenience boundary, not a sandbox.

For SSH, `ssh.rs` reads a private exact-context or unambiguous wildcard route from the user's external configuration. The backend re-reads the selected node and verifies UID before using a fresh InternalIP. OpenSSH can use ProxyJump; Teleport uses the installed `tsh` client and a quoted remote SSH command. Host-key verification defaults to ask; the explicit per-route `"strict_host_key_checking": "no"` opt-out applies to the node SSH command and displays a warning. Host-key/authentication prompts appear inside the terminal.

The interactive destination form defaults to the selected Node and offers manual IPv4/IPv6 mode. `Plan::manual` shares transport and address checks, but deliberately skips Kubernetes identity verification and labels the session SSH IP. It can start while a Kubernetes read is pending, unlike the selected-Node path.

Shift+S in Nodes reuses that identity-check path for a user-entered remote command. The form pins the context/node and requires Ctrl+S; `Plan::remote` sends a single command argument with no remote PTY, including safe argument quoting for the Teleport hop. Only the target login shell interprets the command. App polling retains completed SSH CMD tabs so their output and exit status remain visible. This does not create a web execution API or enable commands in demo mode.

PTY I/O runs outside the UI thread, with bounded queues and explicit backpressure errors. Resizing updates both PTY and emulator dimensions. `Ctrl+C` and Esc are forwarded to the focused terminal. Successful interactive local/SSH exits close the tab after output is consumed; failed exits retain output until dismissed. Exec/forward/utility tabs always retain their output and exit state until explicitly closed.

On Unix, closing a session stops its managed child and foreground process groups, reaps the child, and stops its I/O workers. Temporary overlays are removed when their sessions are dropped. Deliberately detached/background processes are not a managed job service and may outlive their launching shell. Quitting the TUI closes its managed terminal sessions.

Automatic refresh pauses while the console has focus. Returning to resources or closing a session invalidates cached views and requests fresh data. Shell commands themselves have full local/remote user permissions and bypass built-in mutation confirmations. Local AWS/Azure commands use their independently configured CLI credentials. Terminals are TUI-only, excluded from HTTP request deserialization, and disabled in demo mode.

`sessions::Editor` captures a container/shell choice, pod/Service TCP forwarding target, or new utility-pod configuration. An internal `PrepareSession` request validates the plan; exec/forward plans also re-read the exact existing resource before the interactive process starts. Utility plans do not read a nonexistent Pod or create anything during preparation. Exec verifies the selected pod UID and current container state. The PTY runs kubectl directly with explicit context/namespace and optional kubeconfig arguments; it does not interpolate shell commands. Forwards bind only `127.0.0.1`; Service ports are checked against TCP `spec.ports[].port`. A bounded output tail recognizes kubectl's local-listener message without claiming upstream application health. Stopping the local exec process is not proof that arbitrary remote descendants have exited.

### Live container logs

`logstream::Spec` validates the Pod, container and tail, and builds the kubectl arguments. `Stream::start` runs kubectl directly with threads for stdout, stderr and the exit status; it does not go through the backend worker. The stdout thread pushes each line into a shared `Buffer`, which drops the oldest lines past 5,000 lines or 2 MiB. `Stream::demo` produces synthetic lines with no process. `Viewer` is the TUI state: the selected container, `Query` (filter and search), pause position, scroll and match. `app.rs` routes keys to it in `log_key`, and `ui.rs` draws it in `draw_log_stream`. The web (`local.rs`) and the CLI (`commands.rs`) read the same `Buffer` with `since(seq, limit)`, so all three share one set of limits.

### Custom links and browser worker

Shift+L opens Personal, Global, and Cluster tabs from `links.json`'s `personal`, `global`, and `contexts` fields. Filtering and selection apply only to the active tab; changing tabs resets both. `links::Config` shares config paths/patterns with SSH but does not require an SSH route. Exact context keys replace a wildcard's entire list, and ambiguity is reported instead of merging multiple patterns. Personal/global entries do not depend on a context.

The config loader accepts strict JSON of at most 64 KiB, rejects unknown fields and invalid names/URLs, and runs once at startup. An absent default file produces an empty configuration, whereas an absent explicit override is an error. App snapshots matching entries when opening the menu and adds any already loaded Metrics Grafana URL. It never writes bookmarks or reloads them during a menu interaction. The [custom links guide](docs/custom-links.md) documents setup, schema, precedence, keyboard controls, and troubleshooting.

When opening links from Network, `links::from_httpproxies` additionally reads loaded Contour HTTPProxy virtualhost hostnames/TLS and builds root URLs with resource provenance. It does not query Kubernetes, infer paths, or probe hosts. Wildcard/invalid hosts are counted as skipped; configured Cluster URLs win over identical discovered URL strings, without hiding the same URL in Personal/Global. A loading inventory marks the link snapshot partial.

App filters locally; Enter sends the selected HTTP/HTTPS URL to a dedicated browser worker, not the Kubernetes worker or a local shell. Opener status/errors are polled without blocking rendering. The worker does not manage browser authentication or verify the opened service. This is TUI-only; demo mode permits browsing the menu but disables browser execution.

### Explorer, relationships, and workload operations

The ninth TUI tab opens a type picker that combines built-in workload/storage types with `kubectl api-resources --verbs=list -o=wide` discovery. `custom::Type::discovered` accepts comma-separated and bracketed verb lists, validates group/version/plural/scope, and does not list CRD definitions. Discovery results are cached per context; failures are explicit, built-ins remain selectable, and selection during discovery cancels the read before opening that type. Core Secrets are excluded from the catalog. Resource lists use the existing paginated raw-API reader. CRD rows still lead from schemas to instances using a served version. Generic rows preserve raw JSON and report status conservatively.

Relationship loading is an explicit `o` action, not part of rendering or automatic refresh. `relations::report` receives a bounded-list closure, matches owners by UID, and labels node assignment, storage references, and nodepool labels distinctly. Read errors remain unavailable sections. Reports are keyed by context/UID so another object's report is never shown under the current selection; display is capped at 500 lines with a truncation notice.

`operations::Change` describes Deployment scaling, CronJob suspension, Job creation from a CronJob, or deletion of one Pod/Job/Namespace. App dialogs collect intent and exact-name confirmation; reviews scroll independently of the visible confirmation input. The backend checks fresh identity, performs server dry-run, then executes the guarded command. Deletion uses `kubectl delete --raw` with a private temporary DeleteOptions file containing UID/resourceVersion preconditions; dry-run is encoded as `dryRun: ["All"]` in the body. Namespace paths are cluster-scoped, no force/grace-period override is supplied, temporary files are removed on return, and acceptance is distinguished from finalization. Scaling uses replica/resourceVersion preconditions; suspend patches test UID/resourceVersion. Job creation is create-only but cannot atomically pin its CronJob source. Reconciliation warnings do not claim that autoscalers or GitOps are absent. Effective permissions use an explicit namespace with `auth can-i --list`, including its external-authorizer completeness caveat. These additional requests are TUI-only and skipped by HTTP deserialization.

## 9. Metrics and historical charts

`metrics.rs` parses Kubernetes quantity strings and converts them into comparable numeric values. Metrics Server supplies recent node and pod CPU/memory samples. Pod totals sum reported container samples; namespace totals include reported pods, not assumed complete workload coverage. Cluster node totals require matching metrics for the whole node inventory.

Node capacity and usage remain cluster-wide even with a namespace filter. Workloads, their events, and pod samples respect the selected namespace.

`prometheus.rs` is an optional, independent provider for historical node-exporter data. Configuration binds an endpoint to one explicit context; an optional exact cluster-label filter supports shared endpoints. It uses bounded `query_range` requests, validates TLS, does not follow redirects, and preserves missing samples as gaps.

Grafana is a configured dashboard link, not an additional data API. The Prometheus bearer token stays in the backend environment and is not included in browser responses or dashboard URLs.

## 10. How the web frontend differs

`web.rs` embeds the HTML, CSS, and JavaScript into the executable and serves them on `127.0.0.1`. The browser submits typed request envelopes to `/api/command`. Blocking backend work runs through `spawn_blocking`; a semaphore allows one backend operation per server and rejects overlap.

Browser state and DOM rendering live in `web/app.js`. Resource text is inserted as text, not interpreted as HTML. Quota editing uses browser dialogs but calls the same guarded backend operation as the TUI. API mutation requests must supply the required confirmation.

The server validates Host/Origin and requires a random per-startup API token. This helps protect against requests from other sites, but does not authenticate separate local users. Anyone able to access the local service can act with the running user's credentials; it is not suitable for exposure through a proxy, tunnel, or shared deployment.

Web responses are atomic rather than the TUI's progressive page/snapshot stream. Embedded terminals and TUI read-cancellation shortcuts are not web features. Closing the page does not guarantee cancellation of an in-flight command.

## 11. Making changes

For a new resource kind, begin with `Kind` and JSON normalization in `model.rs`, then update backend paths, TUI navigation, inspector rendering, and browser navigation. Check every exhaustive `match`, namespacing rule, and demo fixture.

For a new guarded operation, add a typed request, validate it in the backend, pin context/object namespace, define identity/concurrency requirements, and add confirmations in both frontends. Do not rely on a button being hidden as backend authorization.

For a new detected component, add narrowly scoped aliases and tests in `components.rs`; retain the distinction between workload evidence and namespace hints. For a new historical chart, inspect the existing Prometheus queries, units, context binding, and missing-data behavior before adding rendering.

Run the existing offline checks:

```bash
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
node --check web/app.js
```

Tests use synthetic resources, fake executables, local HTTP fixtures, PTYs, and Ratatui's in-memory backend. They exercise argument construction, cancellation, pagination, quota preconditions, terminal lifecycle/focus, rendering, and HTTP boundaries without requiring a cluster.

Use `cargo run -- --demo` or `cargo run -- --web --demo` to explore synthetic data. Demo mode rejects mutations and terminals. Keep actual kubeconfigs, SSH routes, cloud sessions, private keys, and organizational infrastructure details outside the repository.

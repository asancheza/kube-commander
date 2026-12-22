# Kube Commander architecture

Kube Commander is a Rust application with a Ratatui TUI, a local Axum web interface, and noninteractive CLI commands. All three share Kubernetes models, queries, and guarded operations. CLI/web sensitive capabilities are opt-in. It is not a controller and does not install components in clusters.

For an English code walkthrough, including example request flows and extension points, see [CODE_GUIDE.md](CODE_GUIDE.md).

## Project layout

| File | Responsibility |
|---|---|
| `src/main.rs` | CLI, configuration, interface selection, and terminal loop |
| `src/config.rs` | Shared private configuration paths and anchored context-pattern matching |
| `src/links.rs` | Personal/context bookmarks, URL validation, and asynchronous desktop browser launching |
| `src/app.rs` | TUI state and navigation, requests, cancellation, and results |
| `src/ui.rs` | Ratatui rendering: cards, tables, inspector, charts, and modals |
| `src/theme.rs` | Per-view palettes, preview selection, and UI-only color translation preserving PTY colors |
| `src/views.rs` | Validated local YAML column layouts and loaded-resource/metric cell extraction |
| `src/preferences.rs` | Bounded, validated and atomically saved local UI preferences |
| `src/events.rs`, `src/rbac.rs` | Dedicated event normalization/filtering and binding/role/grant tracing |
| `src/commands.rs`, `src/info.rs` | Noninteractive queries, reviewed/confirmed actions, native sessions and metadata-only information |
| `src/local.rs` | Root-confined web repository operations, bookmarks, command history and leased PTY sessions |
| `src/diagnostics.rs` | Selected/redacted previews and private, no-overwrite local JSON export |
| `src/benchmark.rs` | Actual TUI rendering, RSS, production pagination and cancellation with synthetic fixtures |
| `src/cost.rs`, `src/utility.rs` | Sourced configured compute estimates and bounded utility-image presets |
| `src/command_log.rs` | Bounded in-memory invocation lifecycle records and redacted command previews |
| `src/sessions.rs` | Exec/forward/utility-pod forms and validated kubectl argument plans |
| `src/logstream.rs` | Live `kubectl logs --follow` streams, the bounded line buffer, filter/search and the TUI log viewer state |
| `src/inspector.rs` | Readable resource descriptions derived from the loaded JSON |
| `src/components.rs` | Evidence-based component hints derived from scanned pods |
| `src/argo.rs` | Argo resource normalization, discovery/source states, and synthetic fixtures |
| `src/network.rs` | Discovery-driven network inventory, configured-hostname summaries, scoped component evidence, and synthetic fixtures |
| `src/repos.rs` | Local repository discovery, bounded file access, action forms, and confirmed Git/gh operations |
| `src/quota.rs` | Limit validation, quota review, and structured TUI editing |
| `src/ssh.rs` | Local context-specific routes and SSH/Teleport command plans |
| `src/ssh_terminal.rs` | Local/SSH PTYs, private local kubeconfig overlays, bounded I/O, emulation, and cleanup |
| `src/backend.rs` | Worker, kubectl execution, pagination, limits, and mutations |
| `src/clipboard.rs` | Text copying in a worker independent of Kubernetes I/O |
| `src/model.rs` | Normalized resources, states, identities, and demo data |
| `src/metrics.rs` | Availability, Kubernetes quantities, summaries, and aggregations |
| `src/prometheus.rs` | Provider configuration, PromQL, and historical queries |
| `src/web.rs` | Localhost server, HTTP validation, and API adaptation |
| `web/` | HTML, CSS, and JavaScript without frameworks or external dependencies |

```mermaid
flowchart LR
    CLI[CLI / kubeconfig] --> TUI[Ratatui / App]
    CLI --> WEB[Axum / local web]
    CLI -->|query and action subcommands| BACKEND[Shared backend]
    TUI --> WORKER[Dedicated worker]
    WORKER --> BACKEND
    WEB --> BACKEND
    BACKEND --> KUBECTL[kubectl / credential plugins]
    KUBECTL --> API[Kubernetes API]
    API --> METRICS[Metrics Server]
    BACKEND --> PROM[Prometheus HTTP API]
    WORKER -->|results and partial snapshots| TUI
    WEB -->|JSON| BROWSER[Browser]
```

Grafana integration is a link to the configured dashboard, not an additional API or an iframe.

The TUI Network tab uses a dedicated `Request::Network`, not a synthetic Kubernetes `network` resource. It discovers listable APIs and reads supported namespace-scoped routing, endpoint, policy, and component-pod sources through the existing bounded pagination backend. Each source failure is retained in the discovery report and marks the combined inventory partial; optional APIs are not guessed. `o` reuses the relationship inspector for on-demand route-to-Service-to-EndpointSlice-to-Pod references, with per-report list caching, delegation limits, and explicit cross-namespace/authorization limitations. The feature does not resolve DNS, contact Envoy admin endpoints, read TLS secrets, or mutate cluster state.

Network normalizes and publishes each received resource page through the worker's existing resource-page channel, before the source or combined inventory completes. The first new Network page replaces any cached snapshot, with subsequent pages appended and marked partial. The final inventory retains completed pages even if a later page fails. Services and routing resources are prioritized before the component-pod scan.

The Network type selector is a local filter over the loaded inventory, composed with the text filter and namespace scope. Its menu adds no permanent layout row and remains usable during reads. Header and tabs use one content row plus their separator; the status allocates a second row only while loading. Terminal-dock sizing uses that same busy-dependent layout.

The optional Ctrl+L command panel occupies up to six body rows before the terminal dock is calculated. Both drawing and PTY resizing use this shared layout. Its per-worker/App watch-backed ring retains at most 100 records regardless of panel visibility, so there is no queued logging backlog. Runner spans publish start and completion outcomes with duration; interrupted processes use typed cancellation/timeout classification. Managed PTYs keep their own spans through exit or closure. Output, environment, and shell keystrokes are excluded; known sensitive arguments and payloads are redacted. This covers application-launched backend commands and terminal sessions, not all subprocesses, credential-plugin internals, or HTTP traffic.

Shift+T previews eleven per-view themes and supports confirmation or rollback without backend requests. Linear is the default and shares the website/local web dark palette; Linear Light shares their light palette. The original nine themes remain selectable. `--theme` overrides a saved palette; confirmed interactive changes persist locally. Base widget swatches are translated after rendering, excluding the embedded terminal screen so indexed and truecolor output remain unchanged. Modal areas are themed after their own rendering to avoid remapping already-themed background cells.

`views.yaml` optionally configures resource and Metrics Server table columns, loaded before entering the terminal and copied into a new split App. Exact group/version/plural keys override short resource keys; `explorer` provides a generic fallback. Configured cells reuse loaded JSON or existing metric aggregates, with no worker requests. JSON Pointers can select scalar resource fields but cannot execute expressions. Unknown options, duplicate entries/headers, invalid pointers, and oversized configurations fail startup. Ctrl+R validates a new configuration before replacing the active TUI copy and preserves selection by UID. Web View settings uses the same parser, keeps the last valid server configuration, and stores columns/sorts/panel settings in browser storage. Configured sort order uses numeric-aware comparisons; metric CPU/RAM comparisons use unrounded values. Overview health cards navigate to their resource lists; node tables additionally expose configured cost estimates or N/A.

The utility-pod form adds a create-only session plan rather than routing through resource-identity verification. Namespace, name, image, explicit context, and RUN confirmation are validated before PTY launch. The generated Pod disables service-account token mounting and sets resources plus a one-hour active deadline. It does not bypass admission or RBAC; normal kubectl `--rm` cleanup is requested, but interrupted sessions may leave Pod objects. Demo paths cannot create utility sessions. Web exposes both separately confirmed creation with server dry-run and attached managed sessions behind `--allow-sensitive`, retaining loopback/Origin/token safeguards.

Dedicated Events reads reuse bounded pagination without the Overview's Warning-only selector, then normalize core/v1 or events.k8s.io/v1 observations. Filters do not issue extra requests. RBAC reads four source lists with explicit partial-source warnings, derives grant traces from bindings/role rules and aggregation selectors, and does not impersonate subjects or claim full authorizer/admission decisions.

CLI queries dispatch directly to the shared backend; live queries require an explicit context. Metadata and synthetic benchmarks are dispatched before cluster backend setup. Diagnostic callers select whitelisted sources, show the redacted preview and require explicit local export confirmation; private filesystem exports refuse overwrite. Arbitrary prose remains a documented redaction limitation. Benchmarks exercise the production runner/pagination/cancellation with owned local fixtures and measure real TestBackend rendering at 150x45; results do not predict actual API/network/authentication costs.

CLI mutations preview their intent unless both the sensitive gate and exact confirmation are present. Repository and local bookmark commands do not require a cluster context. Terminal commands use the existing PTY, SSH planning and kubeconfig-overlay code rather than shell-interpolated command construction.

The web command API deserializes validated discovery, Network, relationships, permissions and workload-change requests. A separate authenticated `/api/local` adapter constructs repository browsers only under the configured root and owns at most eight managed PTYs. Existing Kubernetes writes also require startup opt-in. Sessions have per-ID 45-second heartbeat leases, with a weak-reference cleanup worker; dropping the server releases its sessions. PTY polling/input bypasses the Kubernetes semaphore. Input/output remain bounded, VT100 screen cells preserve colors, and closure reuses owned-process cleanup. This is local-user access, not multiuser authorization.

VT100 0.16 fixes scrollback offsets beyond the visible screen height. Ratatui 0.30 provides compatible Unicode-width dependencies; terminal rendering uses the maintained borrowed-cell and mutable-screen APIs.

Web split panes load the same application in same-origin frames with independent page state. CSP permits only same-origin ancestors and assets; other origins remain denied. Inventories are still complete JSON responses, not incremental TUI streams. The web's light/dark palette and CLI's noninteractive output are interface-appropriate differences, not identical TUI rendering.

## Cluster connection and identity

Startup enumerates kubeconfig contexts. If `--context` was not provided, the interface requires choosing one before querying Kubernetes. The kubeconfig's `current-context` is not modified.

Each request carries a `Target`: an explicit context and an optional namespace. `kubectl` resolves credentials, including `exec` plugins; Rust does not implement Kubernetes authentication itself. Therefore, `kubectl` and those plugins must be available on the machine.

Commands are built as `std::process::Command` arguments without shell interpolation. Context and kubeconfig options are placed after the command to maintain compatibility with the plugin dispatcher.

## TUI: work outside the rendering thread

The main thread handles keys, polls results without blocking, and redraws approximately every 100 ms when there is no input. Kubernetes I/O runs in a dedicated worker with a request queue.

`main::Panes` optionally owns two independent Apps/workers. F12 toggles the left/right split, and F11 routes subsequent input to the other App. The right App inherits the initial context/namespace but starts in Pods; later navigation is independent. Rendering and modal bounds are restricted to each pane, and PTY sizing uses that pane's dimensions. A hidden right App remains polled to drain results/terminal output, but does not auto-refresh. Its state survives toggling. Exit is guarded against mutations in either App.

Repositories use an internal, non-deserializable backend request and the bounded subprocess runner, with an explicit working directory and noninteractive Git/gh prompts. File access rejects traversal, `.git`, symlinks, binary/oversized previews, and overwrites on creation. Parent navigation changes the browsing root explicitly rather than permitting relative traversal inside file operations. Each mutation requires a validated form and `RUN`; there are no implicit publishing steps. External editing leaves raw/alternate-screen mode and restores it afterward; absent EDITOR selects Vim with filetype plugins/indentation, syntax, and basic navigation/status options enabled, without writing user configuration. Explicit EDITOR arguments are preserved.

Communication is split across:

1. An `mpsc` queue sends `Request` to the worker, and another returns the final `Reply`.
2. A `watch` channel publishes the current query, including the resource count accumulated during pagination.
3. Another `watch` channel publishes the latest partial Overview snapshot. Old snapshots are not queued, and the snapshot is not cloned on every frame.
4. An `mpsc` channel delivers resource pages to the TUI table.

### Incremental Overview

The TUI does not wait for all sources to finish before displaying results. Panels distinguish these states:

| State | Meaning |
|---|---|
| `Loading` | Query pending or in progress; not displayed as zero or as an error |
| `Partial` | Counts from pages already received; shown as partial, not as totals |
| `Available` | Real data is available |
| `Unavailable` | Explicit error, such as RBAC, timeout, or a missing source |

The backend publishes a snapshot after each source, in this order:

1. Node inventory and health.
2. Node metrics and CPU/RAM capacity.
3. Warning events, publishing a latest-20 sample after each page.
4. Pod summary.
5. Deployment summary.
6. StatefulSet, DaemonSet and ReplicaSet readiness: ready, degraded (fewer ready than desired) or idle (zero desired).
7. Job outcomes: active, complete, failed or suspended.
8. PersistentVolumeClaim phases in the selected scope, then PersistentVolume phases cluster-wide.
9. Pod metrics.
10. Cluster name from the selected, minified kubeconfig context.
11. Kubernetes API server `gitVersion` from the selected context's `/version`.

Steps 6–8 are six separate sources, each paged with running `Partial` counts. One that fails, for example a namespace-scoped user who cannot list cluster-scoped PersistentVolumes, is marked `Unavailable` on its own card and does not stop the others.

Reads are sequential; the improvement is publishing results per source, not launching all queries simultaneously. Nodes and CPU/RAM are prioritized so large workload lists do not hide basic information.

Cluster identity and version have separate availability states and 5 s/8 s command
timeouts. They run last so slow metadata queries do not hold back health panels.
The version is never inferred from local kubectl or kubelet versions. Failed
identity/version reads do not discard other data, and cancellation finalizes
their pending states along with the other sources. Both interfaces expose the
metadata; the TUI uses an adaptive info band with errors available in the F3 JSON
snapshot.

The progress counter reports **sources that have finished**, including those that finished with an error. It does not estimate the percentage of resources downloaded or the remaining time. Animation continues between network updates.

TUI resource lists publish each page's rows through an `mpsc` channel; the table and inspector can display them while the download continues. Node, pod, and deployment summaries accumulate each page and publish `Partial` counts. None is presented as a complete inventory until its final page arrives. Subsequent errors do not turn a partial table into a complete list. CPU/RAM totals require exact coverage of the node inventory.

Warnings are grouped by reason and namespace using the 20 most recent events in the sample. Each received Event page is merged, sorted, truncated, and published as partial; a late failure retains completed pages' sample and records a warning. A group's counter counts records in that sample, not historical occurrences across the cluster.

Component hints are derived from the same pod pages, not an additional source/query. Known names, selected labels, image basenames, and namespaces observed on pods produce bounded evidence. Namespace-only hints are weaker than workload signals. Partial/failing pod scans remain partial/unavailable, and namespace filtering limits detection; this is not an authoritative installation or health inventory.

### View cache

The TUI keeps up to four complete inactive resource lists in memory. Each entry belongs to the exact combination of context, namespace, and resource type; it includes rows, filter, selection, and update timestamp. Switching views moves this data without cloning it to maintain a second active list. The oldest entries are discarded when the limit is reached.

Returning to a view restores its snapshot immediately. Its timestamp determines when a refresh is due according to `--refresh-seconds`; `r` forces a query. An existing complete list stays visible during refresh, marked as cached, and is replaced when the refresh finishes. Initial loads are displayed page by page. Incomplete lists do not enter the cache. Overview and Metrics also reuse their latest snapshot for the active scope.

The cache is TUI-only, is not persistent, and is invalidated when mutations begin. Namespace/context changes discard telemetry snapshots to avoid displaying metrics from one scope under another scope's name.

### Clipboard and prepared commands

The clipboard worker is created only when copying. It uses `arboard` for text, without image support or clipboard reads. It keeps its clipboard owner alive for X11 and reports results or errors to the TUI loop.

The `:` menu generates Describe, YAML, Watch, and, where applicable, Top or Logs templates. Templates pin the context, resource namespace, and explicit kubeconfig. Each argument is escaped as a POSIX shell word, including quotes in context names and spaces in paths.

Selecting a template and pressing Enter **only copies text**. It does not pass through `Backend::execute`, start kubectl, or evaluate a shell. Execution remains an explicit user action in another terminal or in the embedded local console.

### Readable resource inspector

The right-hand pane uses `inspector::describe` to turn the selected resource's existing JSON into labeled sections rather than displaying a raw document by default. Node descriptions include scheduling, system information, capacity, and taints; pod descriptions include placement and individual containers; deployment descriptions include rollout counters and template containers; namespace descriptions include phase and finalizers. Conditions and labels are shown separately.

Container statuses are matched by name, including init and ephemeral containers. Missing status values are explicitly marked as not reported, not replaced with zero. The renderer highlights waiting/failed containers and unhealthy conditions. Descriptions do not require extra kubectl calls or an external AI service. `v` toggles raw JSON in the same pane and resets its scroll position; `F3` still opens the complete JSON. This presentation is TUI-only.

TUI JSON rendering adds syntax colors, logical line numbers, and indentation guides while preserving the original JSON. ResourceQuota descriptions separate configured hard limits from observed usage and enforced limits.

### Cancellation

`Esc` marks a read as cancelled. The backend checks that flag before new queries and while waiting for processes. On Unix, the local `kubectl` process group is terminated, including plugins that inherited its pipes.

Panels already received remain available. Pending panels move to an explicit cancelled state; they are not presented as successfully loaded. An in-flight Prometheus HTTP query finishes according to its timeout, up to 8 s. This shortcut does not cancel mutations.

Navigation shortcuts during a read are not discarded: they retain the latest requested key, cancel the previous query, and apply that navigation once the worker confirms completion. A mutation is never replayed this way.

### Live container logs

`l` on a Pod opens a live log viewer. Each stream is its own `kubectl logs --follow --timestamps` child process, outside the single request worker, so a long-running follow never blocks other reads. It has no `--request-timeout`, because kubectl applies that to the whole request. One container is streamed with `--container`; all containers use `--all-containers --prefix`, and the container name is parsed from the prefix. The container must be in the Pod spec; a Pod with one container selects it.

Lines go into a ring buffer bounded to 5,000 lines and 2 MiB. A line longer than 4 KiB is cut and marked. The oldest lines are dropped first and the count is shown. Control characters are removed. Pause freezes the view at a sequence number while reading continues, and shows how many lines are waiting. The filter keeps lines that contain every term, `!term` hides lines, and search highlights matches without hiding lines. Closing the viewer, switching container or quitting stops kubectl; on Unix the whole process group is stopped.

The web uses the same streams through leased `log_start`/`log_poll`/`log_stop` commands: at most four streams, each closed when it is not polled for 45 seconds. Log streams are read-only and do not need `--allow-sensitive`. `kube-commander logs <pod> --follow` streams in the CLI until Ctrl+C.

### Custom links and browser worker

Shift+L opens a local bookmark menu with Personal, Global, and Cluster tabs. Personal/global arrays remain independent, while Cluster combines exact or unambiguously matched context links with discovered HTTPProxy entries. Exact keys replace the wildcard context list rather than extending it. Tab/Shift+Tab and Left/Right change the category and reset the query/selection. This is local categorization, not automatic sharing.

The JSON is separate from SSH routes; both reuse `config.rs` for paths and pattern matching. `links::Config` loads once at startup, with strict fields, a 64 KiB limit, and HTTP/HTTPS validation excluding embedded credentials. Missing default files are optional; missing explicit overrides and invalid contents are startup errors. Query/fragment syntax is preserved, and config changes require restart. See the [custom links guide](docs/custom-links.md) for user-facing examples and troubleshooting.

In Network, `links.rs` converts loaded Contour HTTPProxy virtual hosts to HTTP/HTTPS root URLs according to their TLS configuration. Hostname validation rejects wildcard/invalid values and reports skipped counts; delegated proxies have no independent link. Deduplication preserves configured Cluster bookmarks over identical discovered URLs without removing Personal/Global entries. Partial inventories are explicitly labelled, and reopening the menu captures newer rows. An already loaded Metrics Grafana URL may also be included.

Desktop browser launch runs in its own worker with a ten-second opener timeout, direct process arguments, and explicit error reporting, independent of Kubernetes reads. Each split App retains its own menu/context. No network call or browser is launched merely by loading configuration or opening the menu; opener success is not a service health or authentication check. Browser execution is disabled in demo and excluded from the web API.

### Interactive node SSH

The application loads a local context-to-route mapping from `$XDG_CONFIG_HOME/kube-commander/ssh.json`, or `~/.config/kube-commander/ssh.json` when XDG is unset. `--ssh-config` overrides that path. An absent default file leaves SSH unconfigured; unreadable, malformed, or oversized files produce explicit errors. Files are limited to 64 KiB, and unknown fields and invalid users/bastions are rejected. User fields may be omitted to retain SSH's normal login defaults. Exact context keys take precedence over case-sensitive, whole-name `*` patterns. Multiple matching patterns fail explicitly rather than selecting an arbitrary route. There are no built-in corporate hosts, credentials, region mappings, hostname interpolation, or automatic context fallbacks.

Routes default to `strict_host_key_checking: "ask"` and may explicitly opt out with `"no"`. The option is passed directly to the node SSH command (including the quoted inner SSH command for Teleport), not to Teleport or the separate ProxyJump client's bastion authentication. Plans carry the opt-out flag so the terminal displays a warning. Known-hosts storage is not redirected or discarded.

Shift+S opens a single-command form pinned to context/node/UID. Ctrl+S validates the one-line command and uses the existing `SshNode` identity read before constructing `ssh::Plan::remote`. The plan passes the command as one SSH argument, disables the remote PTY with `-T`, and omits Teleport's interactive `-t`; no local shell evaluates the text. The node's remote shell intentionally interprets it. Completed command tabs retain output/nonzero exit status rather than being automatically removed by App polling. Interactive SSH retains its existing behavior.

Interactive SSH now opens a destination form: selected Node (fresh UID/InternalIP verification) or explicit manual IP. The manual plan shares transport construction and address validation but bypasses Node reads intentionally; it works while a read is pending or the VM is not registered. Its SSH IP label distinguishes this path. Context, mutation state, demo mode, and the eight-tab limit are checked before launch.

Pressing `s` in Nodes sends an internal-only `SshNode` read to the existing worker. The backend re-reads the node with the pinned context and checks its UID against the selected snapshot before returning fresh metadata and addresses. This request is excluded from HTTP deserialization; the web interface cannot start SSH sessions.

The application selects a valid fresh `InternalIP`, preferring IPv4, and builds an immutable command plan. It does not substitute external IPs. The verified response queues the session immediately, with no typed-name confirmation. Reads and connections are separate operations, not an atomic guarantee against address changes.

OpenSSH bastions use `-J` (ProxyJump). Teleport routes use `tsh ssh -t` and a POSIX-quoted remote SSH command; agent forwarding requires explicit opt-in and is disabled on the inner hop. Local execution uses `Command` argument vectors, not a local shell. Node IPs are parsed as `IpAddr`, and the configuration cannot provide arbitrary commands or executable paths.

The client runs in a separate PTY using `portable-pty`, while the application's terminal remains in raw mode and its alternate screen. Bounded input/output channels isolate PTY I/O from the UI loop. `vt100` interprets output; Ratatui draws the resulting cells, ANSI colors, attributes, and cursor inside the lower terminal dock. Remote escape sequences are not written directly to the host terminal, and there is no remote clipboard bridge. The PTY and emulator resize with the available panel.

While the terminal is focused, keys are handled before resource shortcuts: `Ctrl+C` reaches the remote terminal, Esc remains available to terminal editors, and `Ctrl+]` closes the tab. `F7` returns to resources without disconnecting; `Ctrl+PgUp/PgDn` selects another terminal tab. Successful exits close automatically; nonzero exits preserve terminal output and exit status until dismissed. Automatic Kubernetes refresh pauses while terminal input has focus. Closing a running session stops its managed child and foreground process groups on Unix, closes the I/O channels, joins workers, and reaps the child.

SSH uses the installed clients and existing credentials rather than embedding an SSH protocol implementation. Host-key and authentication prompts are rendered in the panel; it does not automatically accept host keys unless the route explicitly disables verification, and it does not edit SSH configuration. The application invalidates cached views after the session; shell commands themselves are outside the Kubernetes mutation confirmations. Demo mode rejects SSH.

### Tabbed local shells

Local, SSH, container exec, port-forward, and utility-pod sessions share the PTY engine and an eight-tab limit. `F7` opens the first local shell or toggles resource/terminal focus; `F8` adds a local tab and `F9` lists sessions for focus or explicit stop/close. The internal-only `LocalShell` request retrieves the selected context metadata with `kubectl config view --minify`, without `--raw` or a cluster API query. HTTP deserialization excludes this request.

The local session creates a private temporary kubeconfig overlay containing the initial current-context, cluster/user references, and namespace. The child's `KUBECONFIG` merges this overlay before the original explicit kubeconfig, existing KUBECONFIG paths, or default home configuration. Original files and credential data are not copied or rewritten. All-namespaces listing scope maps to `default` for the shell. The temporary file lives with the session and is removed when it is dropped.

Each tab starts `$SHELL -i` (fallback `/bin/sh`) with initial context/namespace labels and environment variables. Later resource navigation does not retarget an existing tab. Shell startup files, explicit flags, and commands can override that initial state: the labels are not a live authority or sandbox. Commands have the user's full local permissions and bypass built-in confirmations.

The worker continues to be polled while terminals are open. All PTYs are resized to the dock dimensions. On Unix, nonblocking I/O lets workers stop even when another process retains a PTY endpoint; output is drained during managed-child shutdown. Deliberately detached/background jobs are not a managed job service and may outlive a launching shell. Returning to resources or closing a tab invalidates snapshots. Demo mode rejects local shells.

Container exec and TCP forwarding use validated `sessions::Plan` arguments and an internal preflight read. Context and namespace remain explicit for the process lifetime; exec verifies the pod UID/container state and forwards bind only `127.0.0.1`. A bounded output tail distinguishes forwarding startup from kubectl's reported local listener. Exec/forward tabs retain successful exits as well as failures until explicitly closed. Shutdown owns the local kubectl process, not arbitrary remote container descendants. No interactive processes can be started by HTTP requests or in demo mode.

The TUI Explorer opens a searchable catalog populated by API-resource discovery independently of CRD-definition permissions. Built-ins remain available during failed/in-flight discovery, discovered descriptors are cached only for their context, and core Secrets are excluded. It stores a concrete API descriptor outside `Kind` and uses bounded raw-API pagination for CRDs, served instances, and selected built-in workload/storage types. Inventory caches are not shared with fixed kinds. On-demand relationship reports are keyed by context and resource UID, distinguish ownership from references/labels, preserve per-query errors, and cap display at 500 lines. Workload changes have review/exact-name confirmation, fresh identity checks, server dry-run, and command-specific preconditions; direct scaling may be reconciled by autoscalers or GitOps. Individual Pod/Job/Namespace deletion sends UID/resourceVersion-preconditioned DeleteOptions through raw DELETE, using private temporary files and a body-level server dry-run; acceptance is not finalization and force/finalizer removal is not offered. Namespace-scoped permission rules preserve kubectl errors and the possibility of incomplete external-authorizer results. All these additional request variants are excluded from HTTP deserialization.

## Kubernetes queries and pagination

Lists use Kubernetes REST paths through `kubectl get --raw`, with `limit` and the opaque `metadata.continue` token. Tokens are encoded as URL parameters; namespace paths are not constructed without validating the namespace.

Each page starts with a limit of 100 objects. If its output exceeds 4 MiB, the request is retried with a smaller page size, down to one object. The complete result is limited to 128 MiB and 100,000 objects. Repeated tokens are checked, and `metadata.managedFields` is removed because it is not needed for routine inspection.

Stdout and stderr are consumed on separate threads to avoid blocking pipes. Output limits, timeouts, and process errors are explicit. Metrics Server responses do not use this pagination: an oversized response is shown as unavailable.

## Live metrics and history

Metrics Server provides recent CPU usage and memory working set. Kubernetes quantities are converted from DecimalSI/BinarySI units and exponential notation. Pod CPU sums its containers; namespace aggregations include only reported pods.

Nodes are always measured cluster-wide. Namespace scope limits workloads, events, and pod samples, not cluster capacity.

Prometheus is an independent HTTP source. `--prometheus-context` associates the endpoint with an explicit context; switching contexts does not relabel its data. The optional `--prometheus-cluster` filter restricts the `cluster` label. Aggregated node-exporter queries use `query_range` over 1 h, 6 h, or 24 h windows. Empty series, errors, and gaps are not converted to zeros.

TLS is verified, and redirects are not followed. The Prometheus token is read from the environment and is never returned to the browser or added to the Grafana link.

## Local web interface

Axum serves the `web/` assets embedded in the binary. The browser sends requests to `/api/command`; blocking work runs outside the async runtime through `spawn_blocking`. A semaphore admits only one backend operation at a time. Up to eight read requests can wait for 30 seconds, supporting concurrent split-pane bootstraps without parallel backend execution. Full queues and expired waits produce explicit busy errors. Sensitive operations never queue or retry and fail immediately if another operation holds the gate.

The web API returns each command's complete response. **The per-panel incremental loading and `Esc` read cancellation described above are TUI-only**; the web interface does not currently expose an SSE/WebSocket stream of those snapshots.

The server listens only on `127.0.0.1`, checks `Host` and `Origin`, and requires a random per-process token for the API. It does not enable CORS. CSP and local assets avoid external dependencies; Kubernetes text is inserted using `textContent`, not as HTML.

This does not authenticate different users on the machine. It must not be exposed through a proxy or tunnel or deployed as a shared dashboard.

## Mutations and safety boundaries

An operation requires typing the resource's exact identity. The context is pinned, and the namespace comes from the selected object. Before execution, the object is read again and its UID is compared. This check is not atomic with the mutation: a race window remains.

Drain respects PodDisruptionBudgets and does not use `--force`, `--delete-emptydir-data`, or `--disable-eviction`. A failure may leave the node cordoned after evicting some of its pods. There is no automatic rollback. Rollout restart confirms that Kubernetes accepted the request, not that the rollout has finished.

Quota updates validate a bounded map of nonnegative quantity strings, re-read the object in its actual namespace, verify UID, and reject concurrent changes to the original spec. A fresh resourceVersion and UID are tested atomically in the JSON Patch that changes only `spec.hard`; server dry-run precedes the real patch, with no force/retry fallback. Status-only changes before the fresh read do not invalidate the editor snapshot. Usage, scopes, and scope selectors are preserved. All three interfaces require the exact namespace/name confirmation.

The application uses existing permissions: it does not grant RBAC permissions or elevate privileges. Utility-pod creation has a separate RUN/Ctrl+S-confirmed session workflow with resource/runtime bounds; unlike existing-resource actions, its preflight does not read a Pod that has not been created yet. Argo mutation actions are not implemented. SSH bastions are configured explicitly as described above.

## Read-only Argo inventory

The eighth tab combines Applications, ApplicationSets, and Workflows using `Kind::Argo`. Only opening/refreshing that view invokes API discovery in the selected context: `/apis` identifies the group, and `/apis/argoproj.io/v1alpha1` identifies served resource types. Each served type uses the existing bounded pagination engine with its custom API prefix and the selected namespace scope.

`argo::Inventory` carries rows and independent source states: available with a count, not served, or unavailable with an error and received-row count. The TUI starts with loading sources and consumes normalized resource pages immediately, updating per-source partial counts. Discovery errors fail explicitly rather than becoming absence. Per-type failures preserve both earlier pages of that collection and other successful collections, marking the inventory partial; failed collections do not produce successful zero counts. Refreshes can retain the previous cached snapshot until replacement, as for other resources. Argo inventories bypass the ordinary inactive resource cache so discovery labels are not restored independently of their rows.

Application sync and health remain separate reported statuses. ApplicationSets use controller conditions without claiming application sync. Workflows expose phase and readable timing/template/step details. The combined table supports filtering by type and status, JSON inspection, and copy-only commands qualified with each object's real resource type. No Argo mutations are exposed.

## Demo and testing

`--demo` uses synthetic resources and historical data and rejects all mutations. It does not require a kubeconfig, kubectl, or cluster access. The README GIFs are recorded using this mode.

Tests use fake executables, an in-memory terminal backend, Axum requests, and local HTTP servers for Prometheus. They cover command arguments, identity/UID checks, limits, pagination, cancellation, metric formats, and navigation without modifying clusters.

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
node --check web/app.js
```

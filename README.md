# Kube Commander

A Kubernetes explorer written in Rust: a two-pane TUI inspired by Midnight Commander, a local web interface, and noninteractive CLI commands. All share the same `kubectl` backend, with Metrics Server support and optional Prometheus/Grafana integration. CLI/web writes and real terminal sessions require explicit opt-in and confirmation. No CDNs, telemetry, or JavaScript dependencies.

## In action

Actual recordings of `--demo` mode using synthetic data. They do not connect to clusters or perform mutations.

**Web: overview, resource inspection, Argo sync filtering, and live and historical metrics**

![Web: cluster overview, node and pod inspection, JSON, Argo status filtering, and metrics](docs/media/web-demo.gif)

**Overview, node selection, inspector, JSON, and prepared commands**

![TUI: Overview, nodes, inspector, and kubectl command previews without execution](docs/media/tui-navigation.gif)

**Per-resource metrics and historical charts**

![TUI: metric grouping, CPU/RAM sorting, and switching charts and history windows](docs/media/tui-metrics.gif)

Light-mode recordings: [navigation and inspection](docs/media/tui-navigation-light.gif),
[metrics](docs/media/tui-metrics-light.gif), and the
[local web interface](docs/media/web-demo-light.gif). The website switches all
recordings and reduced-motion posters with its Light/Dark selector.

Read [CODE_GUIDE.md](CODE_GUIDE.md) for an English walkthrough of the code, or [ARCHITECTURE.md](ARCHITECTURE.md) for the worker, incremental loading, and safeguards.
For personal dashboards and daily operations bookmarks, see the [custom links setup and troubleshooting guide](docs/custom-links.md).

## Quick start

### Install a released binary

```bash
curl -fsSL https://raw.githubusercontent.com/asancheza/kube-commander/main/install.sh | sh
```

The installer detects macOS/Linux and ARM64/x86_64, downloads the matching
[latest release](https://github.com/asancheza/kube-commander/releases/latest),
and installs to `~/.local/bin` without sudo or Rust. **Currently, only macOS
Apple Silicon (`Darwin-arm64`) has a published binary.** Other supported
platforms need a matching release asset before installation can succeed.

Add the directory to your shell's `PATH` if needed:

```bash
export PATH="$HOME/.local/bin:$PATH"
kube-commander --demo
```

The installer does not modify shell configuration, install kubectl, or contact
Kubernetes. `kubectl` is required on `PATH` for live clusters; demo mode needs
neither Kubernetes nor a kubeconfig. Failed/empty downloads leave an existing
binary unchanged. Downloads use HTTPS; releases do not currently provide
installer-verified checksums.

To select a release and destination:

```bash
curl -fsSL https://raw.githubusercontent.com/asancheza/kube-commander/main/install.sh \
  | KUBE_COMMANDER_VERSION=v0.1.0 KUBE_COMMANDER_INSTALL_DIR="$HOME/bin" sh
```

### Build from source

Requires stable Rust. Demo mode does not require Kubernetes, a kubeconfig, or `kubectl`.

```bash
cargo run -- --demo
cargo run -- --web --demo
# Web: http://127.0.0.1:7878
```

To use your own clusters:

```bash
cargo run -- --context my-cluster
cargo run -- --kubeconfig /path/to/config --context staging -n payments
cargo run -- --web --context staging -n payments --port 7878
```

Without `--kubeconfig`, `kubectl` uses `KUBECONFIG` or `~/.kube/config`, including merged configurations and credential plugins. Without `--context`, both the TUI and web interface show an initial selector: **no cluster is queried until you choose one**. Passing `--context` makes that choice explicit and skips the selector. Changing context in the application does not modify your kubeconfig. The initial scope is all namespaces; use `-n` to restrict it. `--refresh-seconds 30` changes the automatic refresh interval, which defaults to 15 s.

Exporting `KUBECONFIG` is unnecessary when using `~/.kube/config`. The TUI
startup screen and context picker show the effective source; press **F1** in
the picker or normal resource navigation for paths, file-status diagnostics,
and recovery steps. Bootstrap errors include the same guidance while retaining
the original kubectl error. Reports inspect file metadata, never credentials
or kubeconfig contents, and do not replace kubectl's parsing/merge behavior.
These startup diagnostics are development changes and are not in the published
v0.1.0 binary yet; a new release is required for installed binaries to receive them.

Authentication plugins must be able to run without interactive input: sign in with your provider before opening the application. The TUI shows the query or page currently loading. Overview queries multiple sources and displays them progressively: nodes and capacity first, then Warning events, then workloads, controllers, and storage. Events publish each page's latest-20 sample without waiting for the complete list; a later failure preserves that sample as partial. Pending panels animate; progress counts completed sources, including errors, rather than estimating a download percentage. Incomplete inventory counts are labeled `PARTIAL` and increase with each page; they do not represent cluster totals until loading finishes. This can take longer than listing nodes alone, especially with SSO. During a read, `1`-`9`, `Tab`, `c`, and `n` cancel the previous query and honor the requested navigation instead of ignoring the keys. If you press several, only the latest request is retained. Mutations are not interrupted. `Esc` cancels a read; an in-flight Prometheus HTTP request may take up to 8 s to finish. This shortcut does not cancel mutations.

## Project website

The [project website](https://asancheza.github.io/kube-commander/) keeps its
landing page in [`docs/index.html`](docs/index.html), with installation,
features, demos, and a documentation section linking to
[`docs/guide.html`](docs/guide.html). Both pages share light/dark mode through
`docs/site.css` and `docs/site.js`; `docs/landing.css` styles the landing page
and `docs/guide.js` handles the guide's search and navigation. The landing page
highlights twelve capabilities with workspace and Git demonstrations. The guide
includes searchable feature guides, an interface comparison, configuration
examples, a keyboard reference, and real offline recordings in
`docs/media/`. Light/dark mode follows the system initially and remembers an
explicit browser choice; reduced-motion preferences display static GIF
posters. No build tools, CDNs, or external runtime dependencies are required.

A repository administrator can publish it from **Settings > Pages > Build and
deployment > Deploy from a branch**, selecting **main** and **/docs**, then
**Save**. Once enabled, the project site is available at
<https://asancheza.github.io/kube-commander/>.

## Local configuration

Private configuration lives on the machine running the application, not in Kubernetes or this repository. By default, files use `$XDG_CONFIG_HOME/kube-commander/`, or `~/.config/kube-commander/` when XDG is unset.

| Setting | Default / startup option | Reference |
|---|---|---|
| Personal, global, and cluster bookmarks | `links.json`; override with `--links-config PATH` | [Custom links guide](docs/custom-links.md) |
| Resource/metric columns and sorting | `views.yaml`; override with `--views-config PATH` | [Configurable views](#configurable-views-tui) |
| TUI preferences | `preferences.json`; saved theme, columns, sorting, inspector, command-log visibility and split mode | [Themes and command log](#themes-and-command-log-tui) |
| Optional node compute prices | `costs.json`; override with `--costs-config PATH` | [Node cost estimates](#node-cost-estimates) |
| Node SSH/bastion routes | `ssh.json`; override with `--ssh-config PATH` | [Node SSH](#node-ssh) |
| TUI palette | Linear by default; `--theme linear-light` for light mode; Shift+T previews other themes | [Themes and command log](#themes-and-command-log-tui) |
| Local web appearance | Light/Dark header button; choice saved in this browser | [Local web interface](#local-web-interface) |
| Local repository catalog | Working directory; `--repos --repos-dir PATH` skips cluster selection | [Repository manager](#local-repository-manager) |
| External editor | `$EDITOR`; Vim when unset | [Repository manager](#local-repository-manager) |

Missing default configuration files are optional; a missing explicitly supplied path or invalid configuration is an error. **Ctrl+R** reloads TUI views without restarting and preserves the previous configuration on failure. Web **View settings** validates edited YAML/JSON or reloads the configured file. Columns, sorting and panel settings persist locally; web preferences use browser storage. Server bookmarks, SSH routes and price files still require restart. `--repos-dir`, `--ssh-config`, `--links-config` and `--views-config` also work with web and CLI; `--theme` selects a TUI palette.

## Features

| View | Inspection and actions |
|---|---|
| Overview (home) | Cluster name/API server version, node/workload health (Pods, Deployments, StatefulSets, DaemonSets, ReplicaSets, Jobs), PVC/PV binding, CPU/RAM usage against allocatable capacity, Warning events, and detected component hints |
| Nodes | Readiness, version, cordoned state, readable details, JSON, SSH, cordon, uncordon, and drain |
| Pods | Namespace, status, readiness, restarts, JSON, live container logs (container choice, filter, search, pause/resume, bounded buffer), shells and localhost port-forwards |
| Deployments | Ready/updated replicas, rollout status, JSON, rollout restart, and guarded replica scaling |
| Namespaces | Listing, status, and namespace selection |
| Metrics | CPU/RAM by node, namespace, and pod; Prometheus history and a Grafana link |
| Argo | Read-only Applications sync/health, ApplicationSet controller conditions, and Workflow phases/details |
| Quotas | Namespace ResourceQuota limits and usage, structured editing, review, and guarded updates |
| Events | Dedicated Normal/Warning browser with namespace, resource, reason and seconds-lookback filters |
| RBAC | Read-only user/group/service-account tracing through bindings, roles and effective grant rules |
| Explorer | CRDs and served custom resources, Jobs, CronJobs, Services, PVCs, PVs, and StorageClasses; core Secrets excluded |
| Network | Namespace-scoped hostnames/routes, Services, EndpointSlices, policies, and DNS/Envoy/Contour component evidence; read-only backend tracing |
| Repositories | Local Git discovery, file previews, diffs, editors, and explicitly confirmed file/Git/PR actions |
| Custom links | Personal/global/context bookmarks, loaded HTTPProxy links, and explicit opening |
| Utility pods | BusyBox/Netshoot presets, create-only operations and attached managed sessions |

The TUI Overview uses health cards, capacity bars, and events grouped by reason/namespace. Left/Right moves through the Nodes, Pods, Deployments, StatefulSets, DaemonSets, ReplicaSets, Jobs, PVC and PV summaries; Enter opens the selected one's resource list in the current namespace scope (Nodes and PVs are cluster-wide). Up/Down selects a warning group; Enter opens that warning. Web cards have direct resource-list buttons; controller and storage lists open in the API explorer. Each warning-group count describes the latest-20 sample, not historical cluster totals; F3 opens the full snapshot.

### Events and RBAC explorers

Use **Shift+E** for Events and **Shift+B** for RBAC, then **Shift+F** to edit filters or the subject. Both have dedicated web navigation/forms and CLI commands. Namespace scope uses the normal namespace control. Events normalize repeated observations, sort newest first, and support case-insensitive resource/reason substrings. A time window excludes events with unknown/future observation times. Kubernetes events expire; this is not an audit log.

RBAC reads Roles, ClusterRoles, RoleBindings and ClusterRoleBindings with your current credentials, not impersonation. Supply user groups explicitly; service accounts use their explicit namespace and known Kubernetes identity/groups. Inspect complete rules, binding evidence, resource-name restrictions, non-resource URLs and aggregated roles. Missing sources/roles have warnings, not guessed permissions. **These grants are not a full authorization decision**: ABAC, authorization webhooks, admission and changing cluster state can differ.

### Noninteractive CLI and diagnostics

The CLI requires an explicit context for cluster queries and supports table/JSON output. Repository commands and local bookmarks do not require Kubernetes. `info` reads local metadata only; demo and benchmark never contact Kubernetes.

Network, Explorer, relationships, permissions and Job logs reuse the TUI backend. Sensitive commands show a preview by default: execution requires **both `--allow-sensitive` and the exact `--confirm` value printed in the preview**. There is no generic `--yes`, implicit staging/push, force deletion, or admission bypass. Demo never runs local Git, real sessions, or mutations. Use each command's `--help` for its required resource, namespace, intent and confirmation.

```bash
kube-commander info
kube-commander contexts --output json
kube-commander get pods --context staging -n payments --sort RESTARTS --descending
kube-commander get nodes --demo --output json
kube-commander overview --context staging --output json
kube-commander metrics --context staging --range 6h
kube-commander events --context staging -n payments --event-type Warning --reason BackOff --since-seconds 3600
kube-commander rbac --context staging --subject-kind User --subject alice --groups developers,oncall
kube-commander rbac --context staging --subject-kind ServiceAccount --subject default --subject-namespace payments
kube-commander logs gateway --context staging -n payments
kube-commander logs gateway --context staging -n payments --follow --container api --grep 'error !health'
kube-commander network --demo --output json
kube-commander explorer --help
kube-commander scale --help
kube-commander delete --help
kube-commander quota --help
kube-commander repo --help
kube-commander bookmarks --help
kube-commander session --help
```

CLI sessions use your interactive terminal and retain their selected context/namespace. `Ctrl+]` stops the managed session; SSH, exec, local shells and editors are unrestricted programs with your permissions, not a command allowlist or sandbox. Port-forwards bind only localhost.

**Shift+D** in TUI or **Diagnostics** in web selects `info`, `overview`, `resources`, `events`, `rbac`, `config`, and/or `metrics`. RBAC requires a selected subject. Review the redacted JSON preview before typing `EXPORT` in TUI or acknowledging review before browser download. Nothing is uploaded. Export is bounded to 8 MiB; TUI/CLI create a new private file and refuse overwrite. A failed source is explicit; deselect it if unavailable. No kubeconfig contents or logs are collected. Structured credentials, environment values, annotations and common textual/URL credential patterns are redacted, but **arbitrary messages can still contain sensitive information**.

```bash
# Preview first; review before running the explicitly confirmed export
kube-commander diagnostics --demo --select info,events --output json
kube-commander diagnostics --demo --select info,events --file diagnostics.json --confirm-export
# Synthetic local measurements, not a live cluster benchmark
kube-commander benchmark --resources 10000 --iterations 5 --output json
```

Benchmark reports p50/p95 TUI rendering latency at 150x45 cells, process RSS, actual production-backend pagination against local fixtures, and cancellation latency against a slow local fixture. Resource count is bounded to 1,000-100,000 and iterations to 1-30. The fixture runner requires Unix. Missing RSS is reported as unavailable, and hardware, real API latency, authentication and network costs are not inferred.

All features in these sections are **source-development changes**, not part of the published v0.1.0 binary.

### Node cost estimates

Nodes show configured hourly/monthly compute estimates and price source/date in the inspector. No matching price means **N/A**, never an invented zero. This is not actual spending or OpenCost integration. Monthly estimates use 730 hours and exclude storage, traffic, discounts and actual billing.

Example `costs.json` (illustrative rates, replace with approved pricing):

```json
{
  "currency": "USD",
  "source": "Manually configured example",
  "as_of": "2026-01-01T00:00:00Z",
  "rates": [
    {"node": "worker-a", "hourly": 0.5},
    {"instance_type": "example.large", "spot": false, "hourly": 0.25}
  ]
}
```

Node-specific rules outrank instance-type rules. Instance type uses `node.kubernetes.io/instance-type`; optional Spot matching uses `karpenter.sh/capacity-type`. Unknown capacity cannot match a Spot-specific price. Rates must be finite/nonnegative, unique, sourced and dated.

**Cluster info** appears above detected components in the TUI and near the top of
the web Overview. It shows the selected context, its cluster name from the
effective kubeconfig, and the Kubernetes API server's `gitVersion` from
`kubectl --context=CONTEXT get --raw=/version`. This is not the local kubectl
version or a node's kubelet version. Identity/version reads run after health and
metrics panels have published, so they cannot delay those panels in the TUI.
They have separate loading/error states and bounded 5 s/8 s command timeouts.
Missing metadata is shown as `Unavailable`, never guessed from the context name
or node versions; F3 in the TUI includes the error details. On short terminals,
the info band collapses to one line, prioritizing the Kubernetes version while
the main header retains the context. Demo metadata is synthetic and marked DEMO.

Component detection reuses scanned pods to recognize infrastructure such as KEDA, Karpenter, Cilium, Contour, Grafana, Gatekeeper, Fluent Bit, Shredder, OpenTelemetry, Node Problem Detector, and Alertmanager. The panel wraps complete component names across as many rows as the available height allows while reserving space for the dashboard. If space is still limited, an explicit `+N more` row replaces hidden names. Press `i` in Overview to see all components and evidence; use Up/Down, PgUp/PgDn, or Home/End to navigate that viewer. `?` marks weaker namespace-only hints, and partial scans show loaded counts rather than complete totals. No additional queries are made. These are not authoritative installation or health checks: renamed workloads can be missed, empty namespaces are not scanned through pods, and a selected namespace limits the evidence.

The right-hand TUI inspector defaults to a readable description with sections for identity, scheduling, capacity, containers, resource requests/limits, conditions, and labels, depending on the resource type. Container failures and unhealthy conditions are highlighted. Details are derived from the resource already loaded; opening the inspector does not issue another Kubernetes query. Press `v` to switch between the description and raw JSON, or `F3` to open the complete JSON in a full-screen viewer. TUI JSON includes syntax colors, logical line numbers, and indentation guides without changing the source document. The resource list, inspector, or terminal receiving keyboard input has a bright border and `ACTIVE` title. Selection is retained but dimmed outside the active list. Right/Left or F6 switches list/inspector focus; F7 switches terminal/resource focus. In split mode, only the active view's focused area is highlighted.

Press `o` to explicitly load the **Relationships** inspector. It distinguishes ownership by UID, pod-to-node assignment, storage references, and nodepool label associations. Supported lookups include Deployment → ReplicaSets → Pods, controller-owned Pods, Node → assigned Pods, Service → EndpointSlices, PVC → PV, and Karpenter NodePool → NodeClaims/associated Nodes. Queries are bounded and run only on request, not on every selection or refresh. Node-related lookups are explicitly cluster-wide. Missing permissions are shown as unavailable, never as zero matches. Reports stop displaying after 500 lines and identify truncation; press `o` on a newly selected object to load its report, or `v` to leave relationship mode.

Press `0` for **Network**, then `n` to choose a namespace and `/` to filter by hostname, resource type, or endpoint. API discovery determines which supported resources to query: Ingress, Contour HTTPProxy/legacy IngressRoute, Gateway API Gateway/HTTPRoute/ReferenceGrant, Services, EndpointSlices, NetworkPolicy, and CiliumNetworkPolicy. The tab also displays matching DNS, Envoy, Contour, Kapcom, and Cilium pods using workload-name, label, or image evidence. Namespace-only hints are excluded. Shared infrastructure outside the chosen namespace is not scanned; select all namespaces or its namespace explicitly to see it. Press `i` for source counts, scope, and individual errors. Failed discovery or source reads mark the inventory `PARTIAL`; absent optional APIs are not guessed or queried.

Press `b` in Network to choose a resource type: Services, Ingress/IngressRoutes, HTTPProxy, HTTPRoute, Gateways, EndpointSlices, policies, ReferenceGrants, or component Pods. This local selector combines with the `/` text filter and `n` namespace scope without issuing another query. Counts describe loaded rows only, not installation or complete cluster totals. Selecting a namespace keeps the Network tab and its filters active. Use `b` -> **All resources** to clear the type selector; `Esc` clears only the text filter.

Network shows rows as each Kubernetes page arrives, marked `PARTIAL` until all sources finish. Services and routes load before the potentially large component-pod scan. During refresh, the first new page replaces the cached snapshot and subsequent pages append to it. If a later page fails, rows from completed pages remain visible and the source error is recorded.

Select a route and press `o` to inspect host/path/class/TLS references and follow same-namespace core-Service backends through EndpointSlices to explicit Pod targetRefs, checking Service ports and recorded Pod UIDs. Same-namespace Contour delegation is followed with cycle detection; traces stop after 32 route objects or 500 display lines and reuse lists within one report. Cross-namespace references are displayed but not followed, and Gateway attachment/ReferenceGrant authorization is not inferred. Hostnames are configuration evidence only: no DNS queries, diagnostic pods, exec, live HTTP probes, Envoy admin calls, or secret reads are performed. This does not establish effective datapath health.

Search by name, namespace, status, and summary. Includes a context selector, single-namespace or all-namespace scope, manual/automatic refresh, and an error viewer. The TUI preserves selection by UID when refreshing. Switching views keeps up to four complete inactive resource lists in memory, separated by context, namespace, and resource type. Returning to a view restores its rows, filter, and selection without downloading them again. `r` forces a refresh, and automatic refresh still respects `--refresh-seconds`. During a refresh, the previous snapshot remains visible and is marked as cached; initial loads display each page as it arrives. The cache is not written to disk and is invalidated when mutations begin.

Press **F12** to split into independent left/right views; the right starts with Pods in the left pane's current context and namespace. Press **F11** to switch the active view, then use normal navigation keys (`2` Nodes, `3` Pods, `0` Network, etc.). Contexts, namespace scope, selection, filters, loading, and terminal tabs are independent. Both visible panes refresh through separate workers. Split mode requires at least 130 x 19 terminal cells and shows the resource list or inspector (`Right`/`Left`/`F6`) instead of squeezing both into each half. Dialogs stay inside the active pane. F12 returns to the left view; the right view's state and sessions are retained, but its automatic refresh pauses while hidden. F11/F12 are reserved even with terminal focus. Quitting exits both views and is blocked while either is applying a mutation.

A built-in YAML editor and Argo sync/submit/delete actions are not implemented yet.

### Configurable views (TUI)

Choose which columns appear and their left-to-right order with
`$XDG_CONFIG_HOME/kube-commander/views.yaml` (otherwise
`~/.config/kube-commander/views.yaml`). Create the directory/file yourself, or
start with `cargo run -- --views-config /path/to/views.yaml --demo`.

```yaml
views:
  v1/pods:
    columns: [NAME, NAMESPACE, STATUS, READY, RESTARTS, NODE, AGE]
    sort: {column: RESTARTS, descending: true}
  v1/nodes:
    columns: [NAME, STATUS, VERSION, INTERNAL_IP]
  apps/v1/deployments:
    columns: [NAME, NAMESPACE, READY, STATUS, AGE]
  explorer:
    columns: [IDENTITY, STATUS, SUMMARY]
  karpenter.sh/v1/nodepools:
    columns:
      - NAME
      - {name: CPU LIMIT, path: /spec/limits/cpu}
  metrics/pods:
    columns: [NAME, NAMESPACE, CPU, MEMORY]
  metrics/namespaces:
    columns: [NAMESPACE, MEMORY, CPU]
```

Views without an entry keep their existing columns and widths. Short keys are
`nodes`, `pods`, `deployments`, `namespaces`, `resourcequotas`, `argo`, `network`,
and `explorer`. Exact API keys use `version/plural` for core resources or
`group/version/plural` for grouped resources; they take precedence over a short
key and also apply when browsing that API through Explorer. Exact API versions
must match the version being browsed. `explorer` is the fallback for other Explorer
types. Argo and Network are mixed-resource tables and use their short keys.
Metrics has separate `metrics/nodes`, `metrics/namespaces`, and `metrics/pods`
entries, matching the `t` grouping selector.

| Resource column | Value |
|---|---|
| `NAME`, `NAMESPACE`, `IDENTITY` | Separate names/scope, or the existing combined namespace/name |
| `STATUS`, `SUMMARY` | The application's existing normalized state and summary |
| `TYPE`, `API_VERSION` | Kubernetes kind and API version |
| `AGE`, `CREATED` | Elapsed whole days/hours/minutes/seconds, or the original creation timestamp |
| `READY` | Ready/total regular Pod containers, or ready/desired replicas for Deployments, ReplicaSets, StatefulSets, and DaemonSets |
| `RESTARTS`, `NODE` | Reported regular-container restart total, or assigned Pod node |
| `INTERNAL_IP`, `VERSION` | Node internal addresses, or its kubelet version (not the API server version) |

Metrics accepts only `NAME`, `NAMESPACE`, `IDENTITY`, `CPU` (cores), `MEMORY` (MiB),
`SAMPLE`, and `WINDOW`. Namespace aggregates retain the existing reported-pods-only
scope; they do not have a shared sample window.

Custom resource columns use `{name: HEADER, path: /json/pointer}`. Paths are
**JSON Pointers**, not JSONPath or shell expressions: escape `/` in a field name
as `~1`, and `~` as `~0`. For example,
`/metadata/labels/app.kubernetes.io~1name` reads that label. Only scalar values
are expanded; arrays and objects display `[array]` and `{object}`. Missing,
null, or inapplicable values display `-`; AGE also displays `-` for an invalid
or future timestamp.

Configuration is local and inherited by new split panes. **Ctrl+R** reloads the
active TUI view configuration, retaining old configuration on failure; it is not
a cluster query. Web **View settings** supports validated editing and file reload.
**Ctrl+S** opens TUI ascending/descending sorting; web table headers toggle it.
Comparisons are numeric-aware, including numbered names and numeric custom fields.
Sorting/reload preserve the selected UID. Configured widths
adapt proportionally to the available space; narrow panes may truncate cell
text, so choose fewer columns or enlarge the terminal.

This is not a full K9s `views.yaml` importer: `sortColumn`, `AGE|RW`,
plugins, and shell commands are not supported. Optional `sort` uses a displayed
column header and `descending` boolean; Events/RBAC use `events` and `rbac` keys.
Files are limited to 64 KiB and each entry to 1-16 uniquely named
columns. Unknown options/columns, invalid paths, and duplicate view names are
startup errors rather than silently ignored configuration.

### Themes and command log (TUI)

Press **Shift+T** outside terminal/form/filter input to choose **Linear**, **Linear Light**, **Dark**, **Light**, **Dracula**, **Gruvbox**, **Tokyo Night**, **Catppuccin Mocha**, **Catppuccin Latte**, **Rose Pine**, or **Nord**. **Linear is the default**, using the same near-black surfaces, neutral text, and violet accent as the website and local web UI; Linear Light matches their light palette. The original nine themes remain available. Arrows or Tab preview immediately; Enter keeps the selection and Esc restores the previous theme. Each split view can use a different theme; a new right view inherits the left theme. Embedded terminal contents keep their original colors, including ANSI output. Confirmed theme changes are saved locally; start with `cargo run -- --theme linear-light`, `cargo run -- --theme dark`, or another named palette to override the default. Other CLI values are `linear`, `light`, `dracula`, `gruvbox`, `tokyo-night`, `catppuccin-mocha`, `catppuccin-latte`, `rose-pine`, and `nord`. Palettes adapt the named styles for readable UI text.

The new default and Linear palettes are source changes, not part of the published v0.1.0 binary.

Press **Ctrl+L** outside terminal/form/filter input to toggle a compact command log below the main area. Each view retains the latest 100 application command attempts in memory, including while the panel is hidden. It shows a UTC timestamp, elapsed duration, a command preview, and `RUN`, `OK`, `ERROR`, `CANCEL`, `TIMEOUT`, or `STOPPED`. The panel follows the newest entries; it is not a persistent audit log. Backend `kubectl`, Git, and `gh` invocations and managed terminal sessions are covered. Known sensitive arguments, mutation payloads, commit/PR text, URLs, and pagination query values are redacted; SSH route/remote-command arguments and local-shell input are omitted. Output, environment values, credential-plugin internals, external editors/browser launches, and Prometheus HTTP requests are not logged. Arbitrary names/paths can still appear in previews; review before sharing. Ctrl+L retains its normal shell behavior with terminal focus.

**Container logs (`l`)** on a Pod are a live stream: the last 200 lines, then new lines as kubectl follows. The viewer keeps at most 5,000 lines and 2 MiB, drops the oldest lines first and says how many it dropped; a line longer than 4 KiB is cut and marked. Job logs and `kube-commander logs <pod>` without `--follow`, `--container`, `--tail` or `--grep` are a snapshot: up to 300 lines per container, at most 256 KiB requested per container, and at most 4 MiB of output. Resource lists use real Kubernetes pagination with `continue` tokens: they start at 100 resources per page and reduce that size if a page exceeds 4 MiB. The complete list can exceed 4 MiB, up to 128 MiB / 100,000 resources. `managedFields` are omitted, as in a normal kubectl listing. An oversized individual response or an expired token is shown as an error. Rows already received by the TUI are retained and labeled `PARTIAL`, never presented as a complete list.

## Live metrics and history

**Metrics Server** is queried automatically using the context and credentials from your kubeconfig. Nothing is installed. It requires read access to `nodes.metrics.k8s.io` and `pods.metrics.k8s.io`; Overview also reads nodes, pods, deployments, and Warning events. Each section shows its own RBAC or availability error without replacing missing metrics with zeros.

CPU is expressed in cores and memory in MiB/GiB (working set). Each row shows the sample timestamp and window. Namespace totals include only pods reported by Metrics Server, not necessarily every pod. Node totals are shown only when every node in the inventory has metrics. Node CPU/RAM is always cluster-wide, even when a namespace filter is active; workloads and their events do respect that filter.

For historical charts, configure a Prometheus endpoint reachable from your machine:

```bash
cargo run --release -- --context staging \
  --prometheus-url http://127.0.0.1:9090 \
  --prometheus-context staging \
  --prometheus-cluster staging \
  --grafana-url https://grafana.example.org/d/CLUSTER/overview
```

Add `--web` for the web interface. You must establish access to the endpoint yourself; the application does not create port-forwards, install servers, or infer URLs. `--prometheus-context` is required to avoid showing another cluster's history when switching contexts. Use `--prometheus-cluster VALUE` for a multicluster endpoint: it applies an exact filter on the Prometheus `cluster` label. If your endpoint uses another label, adapt the queries to that label before using it; do not assume the kubeconfig context name matches the label value. Without that flag, the endpoint is assumed to be dedicated to the specified cluster.

Charts use Prometheus `query_range` and **node-exporter** metrics: busy CPU, used memory, received/transmitted traffic (summed across interfaces except loopback), and root filesystem disk usage. Interface traffic can include virtual interfaces; it does not necessarily represent unique application traffic. The available windows are 1 h, 6 h, and 24 h. No values are fabricated for gaps, `NaN`, missing series, or HTTP errors. The **View query** button and Enter in the TUI show the PromQL being used. Historical charts are cluster-wide: selecting a namespace does not make them namespace-specific.

Grafana integration is an optional link to the dashboard configured for that context, not a second metrics API or an iframe.

If Prometheus requires authentication, provide the bearer token through `KUBE_COMMANDER_PROMETHEUS_TOKEN`, never in the URL or CLI arguments. Only the Rust backend uses this token; it is not sent to the browser or Grafana. HTTPS is required when using a token, except for localhost. TLS is verified, system CAs are used, and you can add `--prometheus-ca /path/to/ca.pem`. HTTP redirects are not followed. Prometheus authentication is independent of kubectl.

## TUI keyboard shortcuts

| Key | Action |
|---|---|
| `1` / `6` | Overview / Metrics |
| `2` / `3` / `4` / `5` | Nodes / Pods / Deployments / Namespaces |
| `7` / `e` in Quotas | ResourceQuotas / edit the selected quota |
| `8` / `i` in Argo | Argo resources / API discovery, source counts, and individual errors |
| `9` / `b` in Explorer | Open Explorer / discover and search API resource types, including NodePools |
| `0` / `i` in Network | Open Network / show API discovery, source counts, scope, and errors |
| `b` in Network | Choose resource type independently of namespace and text filter |
| `Enter` on a CRD | Browse its instances using a served version |
| `i` in Overview | Detected components and supporting evidence |
| `Tab` / `Shift+Tab` | Switch views |
| `F12` / `F11` | Split/unsplit left and right views / switch active view |
| `f` outside Metrics | Local repository manager |
| `Enter` / `Backspace` in Repositories | Open directory/repository/file / parent directory |
| `e` / `d` / `i` in Repositories | External editor / staged and unstaged diffs / Git status |
| `j` / `k`, arrow keys | Select a resource |
| `g` / `G` | First / last resource |
| `/` | Filter; `Enter` finishes typing; `Esc` clears |
| `c` | Search and switch contexts |
| Typing in the context selector | Filter context names immediately; Backspace edits the filter |
| `n` | Search and select a namespace |
| `a` | All namespaces; opens Pods |
| `Enter` / `F3` | Full JSON; in Namespaces, `Enter` selects the namespace |
| `Space` / `F2` | Action menu, including utility-pod creation with `RUN` and Ctrl+S |
| `v` | Toggle readable description / raw JSON in the TUI inspector |
| `o` | Load relationships into the inspector for the selected resource |
| `F4` | Effective permission rules in the resource's namespace, or the selected namespace/default |
| `y` / `Y` | Copy the resource name / `namespace/name` reference |
| `:` | Prepare kubectl: Describe, YAML, Watch, Top, or Logs; Enter copies |
| `x` / `u` / `d` | Cordon / uncordon / drain a node |
| `s` in Nodes | Open an embedded SSH shell through the configured route |
| `Tab` / `Ctrl+S` in SSH destination form | Choose selected Node or manual IP / connect |
| `Shift+L` | Personal/global and context-specific links; type to filter, Enter opens browser |
| `Shift+T` | Theme selector: arrows preview, Enter keeps, Esc reverts |
| `Ctrl+L` outside terminals/forms/filter input | Show/hide compact command history |
| `Shift+S` in Nodes | Enter and run one remote SSH command, without an interactive shell |
| `F7` / `F8` | Open/toggle focus of the lower console / new local shell tab |
| `e` in Pods / `p` | Choose container and shell / configure pod or Service port-forward |
| `F9` | List sessions and their states; Enter focuses, Delete stops/closes |
| `Ctrl+PgUp` / `Ctrl+PgDn` with terminal focus | Previous / next terminal tab |
| `Ctrl+]` with terminal focus | Stop/close the current local/SSH/exec/forward tab (`Ctrl+C` interrupts its process) |
| `l` | Live Pod logs: `c`/`C` container, `f` filter, `/` search, `n`/`N` match, Space pause/resume, `w` wrap, `t` timestamps, `r` reconnect. In Explorer's Jobs list, a log snapshot from one kubectl-selected Job Pod |
| `Shift+R` | Deployment rollout restart |
| `r` / `F5` | Refresh |
| `PgUp` / `PgDn` | Scroll the inspector / open text viewer |
| `Esc` during a TUI read | Cancel the read, without cancelling mutations |
| `→` / `←` / `F6` | Focus inspector / return to list / toggle pane |
| `↑` / `↓`, `j` / `k` with inspector focused | Scroll details without changing the selected node |
| `t` / `s` in Metrics | Group by node/namespace/pod; sort by CPU or memory |
| `h` / `[` / `]` in Metrics | Change history window / previous or next chart |
| `f` in Metrics | Show the configured Grafana link |
| `!` | Latest error or kubectl warnings |
| `?` / `F1` | Help |
| `q` / `F10` / `Ctrl+C` | Quit; blocked while a mutation is being applied |

The TUI requires an interactive terminal of at least 65 x 18; use a larger window, preferably at least 100 x 40, to see resources comfortably above the console. On Mac, `Fn+↑/↓` usually maps to `PgUp/PgDn`; function keys may require `Fn`. Enter/F3 opens the full node details; Esc closes that viewer. Tab switches resource views, not terminal sessions. The web interface lists its shortcuts under **Keyboard shortcuts**. In the web interface, you can enter a namespace directly without permission to list namespaces.

### Copying names and preparing kubectl commands

In a resource list, `y` copies only the name and `Y` copies the full identity when a namespace is present. Copying uses the local clipboard of the machine running the TUI and happens outside the rendering thread. If the environment does not provide a clipboard, an error is shown; a failed copy is never reported as successful. On X11, keep the application open or use a clipboard manager that retains the selection after the application exits.

Press `:` with resource focus to open prepared commands for the selected resource. The preview pins the context, the object's actual namespace, and the explicit `--kubeconfig`, if provided at startup. Enter only copies the command; it does not execute it. Paste, review, or edit it in another POSIX terminal or in the embedded local console opened with `F7`. These shortcuts are TUI-only.

### Local repository manager

Press `f` outside Metrics, or start without Kubernetes context selection using `cargo run -- --repos --repos-dir /path/to/repos`. The default repository folder is the working directory. Discovery lists Git repositories in that folder and its immediate children, not a recursive scan. Enter opens a repository, directory, or file preview; the selectable `..` entry and Backspace go up. At a repository's top level, navigation returns to the repository catalog; from the catalog it ascends the browsing root.

Press `e` on a text file to use `$EDITOR`. When unset, Vim starts in non-compatible mode with filetype detection/plugins/indentation, syntax highlighting, line numbers, ruler, command display, and a status line enabled. It still loads your normal Vim configuration; no `.vimrc` is written. An explicitly configured `$EDITOR` and its arguments are left unchanged. Editor arguments are parsed directly, not evaluated by a shell. Files must be regular UTF-8 text without NUL bytes and at most 1 MiB. Symlinks and `.git` paths are blocked. Editing temporarily restores the host terminal, then returns to the TUI and refreshes.

Space/F2 opens actions for creating an empty file, staging one selected file, creating/switching a branch, committing existing staged changes, pushing to an existing remote, or creating a PR with an explicit base/title/body/draft choice. Tab selects form fields; type `RUN` in the confirmation field and press Ctrl+S to execute. Esc cancels. New files never overwrite existing files, directory staging is rejected, commit does not stage implicitly, push does not force, and PR creation does not push or merge. Git identity/hooks and existing `gh` authentication are used. These are local operations with your permissions, disabled in demo. CLI/web equivalents require `--allow-sensitive` and exact confirmation.

### Custom links: Personal, Global, and Cluster

The [custom links guide](docs/custom-links.md) covers first-time setup, daily operations examples, exact/wildcard precedence, validation, browser requirements, and troubleshooting.

Press **Shift+L** in any resource view, including Network, to browse three tabs: **Personal**, **Global**, and **Cluster**. Tab/Shift+Tab or Right/Left changes tabs, clearing the search and selection. Type to filter names/URLs within the active tab, use Up/Down to select, and Enter to request opening in your default browser. Esc closes the menu. Personal holds your bookmarks, Global holds team/common bookmarks, and Cluster combines configured context links with discovered HTTPProxy links. These categories are local configuration, not an automatic sharing/synchronization service. Network opens Cluster by default; other views open the first populated tab. Each split view uses its own context. Links do not trigger Kubernetes queries or cancel an ongoing read. Browser login uses your existing session. Opening is explicit, asynchronous, and disabled in demo mode; opener failures are displayed.

The local configuration is `~/.config/kube-commander/links.json` (or `$XDG_CONFIG_HOME/kube-commander/links.json`); `--links-config PATH` overrides it. Restart after editing. Example with placeholder URLs:

```json
{
  "personal": [
    { "name": "My Jira board", "url": "https://jira.example.org/my-board" }
  ],
  "global": [
    { "name": "Jira", "url": "https://jira.example.org/" },
    { "name": "Wiki", "url": "https://wiki.example.org/" },
    { "name": "ServiceNow", "url": "https://servicenow.example.org/" }
  ],
  "contexts": {
    "my-cluster": [
      { "name": "Grafana", "url": "https://grafana.example.org/d/cluster" }
    ],
    "dev-*": [
      { "name": "Development dashboards", "url": "https://dashboards.example.org/dev" }
    ]
  }
}
```

Context keys use the same case-sensitive, whole-name `*` matching as SSH: exact entries replace the matching pattern's entire context list, and multiple matching patterns produce an error. Personal and Global links remain available without a context. URLs must be absolute HTTP/HTTPS without embedded username/password; do not include credentials or access tokens. Query parameters and fragments are allowed. A Grafana URL already loaded by Metrics is included when not already configured. These bookmarks do not configure Prometheus collection.

In **Network**, Shift+L also includes **NETWORK** links from loaded Contour HTTPProxy `spec.virtualhost.fqdn` values, with namespace/resource provenance. TLS configuration selects `https://`; otherwise the link uses `http://`. Links open the host root `/`, not guessed application paths. Configured context bookmarks take precedence for identical URLs within Cluster; the same URL can still appear independently in Personal or Global. Namespace scope is the loaded Network inventory; text/type filters do not hide links. During loading, the menu labels its snapshot PARTIAL; close and reopen L to include newly arrived pages. Delegated proxies without a virtual host produce no link; wildcard/invalid hostnames are skipped with a count. No DNS or connectivity check is performed, and nothing opens until you select a link and press Enter.

### Tabbed local console

`F7` opens a full local `$SHELL -i` in the lower panel, or toggles focus between an existing terminal and resources. `F8` adds a local tab; up to eight local/SSH/exec/port-forward/utility tabs can coexist. With terminal focus, `Ctrl+PgUp/PgDn` switches tabs, `Ctrl+C` interrupts the terminal command, Esc reaches terminal programs, and `Ctrl+]` closes the selected tab. `F9` lists sessions with their context, target, and state; Enter focuses a session and Delete stops/closes it. Quitting the TUI closes its managed terminal sessions.

Each local tab starts with the selected context and namespace using a private temporary kubeconfig overlay merged with the original configuration. The original files are not changed and cluster credentials are not copied into the overlay. If the application is listing all namespaces, the shell starts in `default`; use `kubectl -A` explicitly. The overlay is deleted when the session is dropped.

Existing tabs retain their initial context/namespace when you change the application's selection. Labels and `KUBE_COMMANDER_CONTEXT` / `KUBE_COMMANDER_NAMESPACE` describe that initial selection, not subsequent shell changes. Startup scripts and explicit configuration/flags can override it. AWS/Azure commands use your existing CLI installations and login sessions; credentials are not inferred from component detection.

This is an unrestricted shell running with your permissions, not a Kubernetes sandbox: commands bypass the application's mutation confirmations. Do not assume closing a shell manages deliberately detached/background jobs. TUI automatic refresh pauses while terminal input has focus; returning to resources invalidates cached views and refreshes. The console is disabled in demo mode. CLI/web can start managed local shells with `--allow-sensitive` and exact confirmation.

### Container shells and port-forwards

In Pods, select a pod and press `e` (or Space → Open container shell). Choose the container and `/bin/sh` or `/bin/bash` with Left/Right, then `Ctrl+S` to start. The backend checks the pod UID and current container state before launching `kubectl exec -it`; the chosen shell must exist in the image. Commands execute with your Kubernetes/container permissions and can change workloads; they do not pass through the application's mutation confirmation API. No shell is installed and there is no automatic fallback.

Press `p` to configure a TCP port-forward. A selected pod or Service prefills the form; otherwise type `pod/NAME` or `service/NAME`, an explicit namespace, and local/remote ports. For a Service, use `spec.ports[].port`, not `targetPort`; selectorless Services and non-TCP Service ports are rejected. Only `127.0.0.1` is bound. Occupied ports and authorization/connection failures remain visible in the session output. `STARTING` becomes `LISTENING` only after kubectl reports the local listener; this does not guarantee application health.

Context and namespace are explicit process arguments and remain fixed when you switch the main view. Existing forwards stay alive while you browse. Exec/forward tabs, including successful exits, remain visible until explicitly closed with `Ctrl+]` or F9 → Delete. Closing or quitting stops/reaps the managed local kubectl process; this is not a guarantee that arbitrary commands already started inside a container are terminated. Both features are disabled in demo mode. CLI `session` commands and web Sessions expose the same managed operations behind `--allow-sensitive` and exact confirmation.

### BusyBox and Netshoot utility pods

In TUI, use **Space/F2 → Create utility pod (BusyBox)**, including on an empty resource list. Select a live context first. The form prefills the selected object's namespace (or selected Namespace), otherwise the current namespace or explicit `default`. F2 inside the form cycles BusyBox/Netshoot presets with tool/permission explanations. Edit namespace, name and image; type **RUN** and press **Ctrl+S** to create and attach. Esc cancels. Demo never creates pods. Registry, RBAC, admission and PodSecurity failures stay visible in the UTILITY tab.

Web Pods offers separately confirmed creation: exact namespace/name confirmation and server dry-run precede creation. Web Sessions and CLI `session` also offer attached BusyBox/Netshoot sessions with `--allow-sensitive` and exact confirmation. Attachment requires the appropriate Kubernetes permissions; inspect and explicitly delete any Pod left behind afterward.

The default image is `busybox:1.37`, with `/bin/sh -i`, `wget`, and `nslookup` (not `curl`). Use an organization-approved image containing `/bin/sh` if required. For example, inside the pod:

```sh
nslookup kubernetes.default.svc
wget -qO- http://YOUR_SERVICE.YOUR_NAMESPACE.svc.cluster.local
exit
```

BusyBox is intentionally small: it does not include `curl`, `tcpdump`, or Midnight Commander (`mc`). For a more complete network toolbox, create another utility pod and replace the **Image** field with an approved Netshoot image, such as `nicolaka/netshoot` pinned to your approved tag or digest. The upstream [Netshoot image definition](https://github.com/nicolaka/netshoot/blob/master/Dockerfile) includes `curl`, `tcpdump`, DNS tools, and `jq`; it does not install `mc`. Existing pods are not upgraded by changing a later form. Packet capture depends on the container's existing capabilities and admission policies and only sees that pod's network namespace; the utility action does not add privileges, capabilities, or host networking.

The pod uses `restartPolicy: Never`, no mounted service-account token, CPU/memory requests of `10m`/`16Mi`, limits of `250m`/`128Mi`, and a one-hour active deadline. The UTILITY tab retains output and exit status until you explicitly close it. No privileged or host-network settings are added. `kubectl run --rm` requests deletion when the attached session ends normally. Interrupted connections, tab closure, or application exit can leave the Pod object behind; the active deadline stops its workload but does not delete the object. If needed, explicitly inspect and delete only your created pod with `kubectl --context=CONTEXT -n NAMESPACE delete pod POD_NAME`. Nothing is deleted automatically by name on tab closure.

### Explorer, workloads, storage, and permissions

Press `9` to open Explorer's type selector and type `nodepools`; Enter lists the objects directly, using the API group, served version, and scope advertised by `kubectl api-resources`. This does not require permission to list CRD definitions. The search matches kind, plural, and API group. Namespaced resources honor the namespace filter; cluster-scoped resources such as Karpenter NodePools do not. The generic viewer does not edit NodePool specs or infer that a particular cloud provider supports Karpenter.

Press `b` in Explorer to reopen and refresh API discovery. Built-in Jobs, CronJobs, Services, PVCs, PVs, StorageClasses, and CRD definitions remain available during discovery; failures are explicit and any cached types belong only to the same context. Core Secrets are excluded from this catalog. Choosing CustomResourceDefinition shows schemas, not instances: select a definition and press Enter to browse its objects, or F3 to inspect its JSON schema. The served storage version is preferred on this definition-based route, otherwise the first served version is used. In Jobs, `l` or Space opens a bounded log snapshot from one kubectl-selected Pod, not all Job Pods; use relationships to identify other owned Pods. Storage inspection shows declared requests/capacity, binding, class, and reclaim policy where reported, not filesystem free space. Use `o` for binding/ownership relationships and F3 for complete JSON.

Space offers deletion for individual Pods, Jobs, and Namespaces, with a scrollable review and exact resource identity confirmation. Namespace deletion covers its entire contents, including Secrets and PVCs, and may delete backing storage depending on reclaim policy. Pod deletion bypasses PodDisruptionBudgets and controllers may recreate the Pod; Job deletion requests background garbage collection of owned Pods. A fresh identity check and server dry-run precede an atomic UID/resourceVersion-preconditioned DELETE. No force, zero grace period, finalizer removal, or bulk deletion is used. Success means deletion was accepted, not that termination/finalization has finished. Demo mode never deletes resources.

Replica scaling lives in **Deployments (`4`) → Space → Scale replicas**. Enter the desired count, review the warning, and type the exact `namespace/name` to confirm. The backend checks identity, validates with a server dry-run, and uses replica/resourceVersion preconditions. HPA, KEDA, operators, or GitOps may override manual scaling; no absence of reconciliation is assumed.

In Explorer's CronJobs list, Space offers suspend/resume scheduling and creation of a new Job from the CronJob template. Both require review and exact resource identity confirmation, a fresh identity check, and server dry-run. Suspension does not stop existing Jobs. Resuming may execute missed schedules, and manually creating a Job can duplicate work without enforcing the CronJob concurrency policy. Job creation is create-only, never an overwrite; its source cannot be atomically pinned across validation and execution. Demo mode never applies these changes.

Press `F4` with resource focus to run `kubectl auth can-i --list` in the object's namespace, otherwise the selected namespace or explicitly reported `default`. All-namespace browsing is not an all-namespace permission assertion. The report may be incomplete with external authorizers; errors and kubectl warnings remain visible, and every actual operation is still authorized by the server.

### Namespace ResourceQuotas

Press `7`, select a quota, and press `e`. Quotas belong to namespaces, which can each have multiple quota objects. In the TUI editor, Enter edits a value, `k` edits its key, `a` adds a limit, Delete removes a limit, and `Ctrl+U` clears the current input. `Ctrl+S` opens the review; apply only after typing the exact `namespace/name`. Esc discards the editor. The web interface provides the same limit-edit/review/confirmation workflow.

Only `spec.hard` changes; usage, scopes, and scope selectors are not edited. The backend rejects concurrent spec changes, performs a server dry-run, and uses UID/resourceVersion JSON Patch tests for the real update. There is no force overwrite. Lower limits can block new admissions without evicting existing pods. GitOps-managed quotas may be reverted: prefer editing their source in Git.

## Argo resources

Press `8` in the TUI or select **Argo** in the web sidebar. Opening this view discovers the selected context's `argoproj.io/v1alpha1` APIs, then lists supported Applications, ApplicationSets, and Workflows. It does not scan other contexts, depend on management-cluster naming conventions, or assume the `argocd` namespace. The normal namespace selector applies: choose all namespaces to include workflows stored outside `argocd`.

Applications show sync and health separately (`Synced / Healthy`, `OutOfSync / Degraded`, etc.). ApplicationSets expose their controller conditions, not an application sync status. Workflows show their reported phase; the TUI inspector includes timing, messages, template references, and up to 20 reported steps. Enter/F3 opens the full object JSON. Filter with `/` by type, name, sync/health, or workflow phase.

The TUI publishes the first page immediately and appends subsequent pages instead of waiting for the whole inventory. Page size starts at 100 objects and can shrink for oversized responses. Counts remain partial while loading; the source bar reports per-type progress. Filtering and JSON inspection work on received rows while the rest load. A later error preserves earlier pages as partial data. The web still returns one complete response per refresh.

The source bar distinguishes an API that is **not served**, an available API with **zero objects in scope**, and a failed read such as an RBAC denial. Press `i` for the complete discovery/error report. A failed discovery is not treated as absence, and mixed results are marked `PARTIAL`. API presence is not proof that its controller is healthy. This view needs API discovery access and list permission for each resource; it does not require listing CRDs. It is read-only: no sync, retry, submission, deletion, or Argo-server login is performed.

## Node SSH

Managed SSH uses the installed `ssh` or `tsh` client, keeping the context and node visible. The TUI opens an embedded panel; CLI `session` and web Sessions offer the same selected-node or manual-address plans with `--allow-sensitive` and exact confirmation. SSH is disabled in `--demo`.

Keep real context names, bastions, and usernames in the private SSH configuration **outside the repository**. The application does not include company-specific routes. Kubeconfig files, SSH keys, and authentication sessions must also remain outside the repository. The optional repository-root `ssh.local.json` filename is ignored by Git, but an external file is preferred.

Create a **local** JSON file outside the repository at `~/.config/kube-commander/ssh.json` (or `$XDG_CONFIG_HOME/kube-commander/ssh.json`). It is loaded automatically on startup; `--ssh-config PATH` overrides that location. Keys match context names exactly or use `*` for zero or more characters, for example `ethos*-dev-*` and `ethos*-stage-*`. Matching is case-sensitive and covers the whole name; `?` and bracket syntax are literal. Exact routes take priority. Multiple matching patterns produce an ambiguity error: use non-overlapping patterns or add an exact override. A pattern reuses one fixed route, so only group clusters that actually share that transport/bastion. The application does not infer networks, interpolate hostnames, or choose a bastion from a region name. Restart after editing this file:

```json
{
  "contexts": {
    "stage-example": {
      "transport": "ssh",
      "user": "your-node-user",
      "bastion": "jump.stage.example.com",
      "bastion_user": "your-bastion-user"
    },
    "prod-example": {
      "transport": "teleport",
      "user": "your-node-user",
      "bastion": "jump.prod.example.com",
      "bastion_user": "your-teleport-user",
      "forward_agent": true
    }
  }
}
```

```bash
cargo run --release -- --ssh-config "$HOME/.config/kube-commander/ssh.json"
```

The Nodes table shows an **INTERNAL IP** column; the inspector lists full node addresses. Press `s` or choose SSH from the Space action menu to open a destination form. The default confirms the selected Node; **Tab/Left/Right** switches to **manual IP**, and **Ctrl+S** connects. For the selected Node, the application reads it again, verifies that its UID has not changed, and uses its fresh `InternalIP` (IPv4 preferred, otherwise IPv6). Missing or invalid addresses produce an error; it never falls back to an external address. This read/check is not atomic with the eventual connection; host-key verification remains essential.

Manual mode accepts an explicit IPv4/IPv6 address and uses the selected context's SSH route without contacting Kubernetes or validating a Node UID. It works with an empty node list or while a Kubernetes read is pending, useful for a VM that has not registered with kubelet. Obtain the correct address from a trusted cloud inventory; there is no automatic VM discovery or hostname resolution. Unspecified, multicast, and loopback destinations are rejected. The tab is labelled **SSH IP** to distinguish the unverified Kubernetes identity. SSH credentials/reachability are still required; demo mode, the terminal limit, and in-progress mutations prevent connection.

Type directly into the embedded shell. `Ctrl+C` interrupts the remote command, and Esc is passed through for terminal editors. Run `exit` to close the tab normally, or press **`Ctrl+]`** to disconnect locally. The lower panel resizes with the TUI and displays an agent-forwarding warning when enabled. `F7` returns focus to application navigation without disconnecting; automatic refresh pauses while the terminal is focused. Failed connections keep their terminal output visible until `Ctrl+]` closes that tab.

For a single command such as `uptime` or `ls /tmp`, select a Node and press **Shift+S**, or Space -> **Run SSH command**. The form pins the context, node, and UID; type one command and press **Ctrl+S** to execute, **Ctrl+U** to clear, or Esc to cancel. The backend rechecks the node UID and InternalIP using the existing SSH route. No interactive remote shell/PTY is requested; the remote login shell interprets the command, including quoting and pipes. Output and exit status remain in an **SSH CMD** tab after completion; F7 returns to resources and Ctrl+] closes the tab. Commands run with your remote login permissions and can modify the node; they bypass Kubernetes mutation confirmations. Login/host-key prompts can still appear according to your route and SSH configuration. CLI/web selected-node SSH sessions also accept a remote command with sensitive opt-in and exact confirmation; demo rejects execution.

With `"transport": "ssh"` and a bastion, the command uses **ProxyJump** (`ssh -J user@bastion user@node-ip`), which normally does not require agent forwarding. Omit `bastion` for direct SSH. Both user fields are optional: `bastion_user` defaults to `user` when provided; if neither is set, the SSH client uses its normal configuration and login defaults, as in `ssh -J jump.example.com node-ip`. OpenSSH handles existing identities, certificates, and SSH configuration; the jump host uses your normal OpenSSH configuration.

With `"transport": "teleport"`, the command uses `tsh ssh -t [optional -A] user@bastion` to run a quoted `ssh -t user@node-ip` command remotely. Sign in with `tsh` first. Agent forwarding is **off by default** and is enabled only by `"forward_agent": true`; the inner SSH connection does not forward the agent onward. A host receiving a forwarded agent can use it while the connection is active, so enable this only for trusted bastions.

Host-key verification defaults to `ask`. A route can explicitly set `"strict_host_key_checking": "no"` to pass `StrictHostKeyChecking=no` to the node SSH command; the terminal displays an identity-verification warning. This accepts unverified host keys and removes protection against server impersonation, so use verified known_hosts entries or host certificates instead when possible. `"ask"` restores the default; other values are rejected. This setting does not change Teleport authentication or the SSH client's separate bastion configuration. The application does not discard known_hosts, change `~/.ssh/config`, load private keys, or modify your agent. Host-key and authentication prompts appear **inside the embedded terminal**; verify unfamiliar fingerprints through a trusted channel. For “Too many authentication failures,” select the intended identity in the appropriate SSH configuration rather than disabling verification. SSH can run arbitrary commands under your login outside the application's Kubernetes action safeguards; resource caches are invalidated when the session returns.

Do not commit corporate bastion mappings, credentials, or copied internal conversations. A repository-root `ssh.local.json` is ignored as an additional precaution; the examples above contain only placeholder hosts.

## Operations and precautions

- Existing-resource Kubernetes mutations require typing the exact identity: `name` for nodes, `namespace/name` for namespaced resources. Utility-pod creation instead requires `RUN` and Ctrl+S in its creation form; repository actions also use their own `RUN` confirmation. Commands typed in local/SSH/container shells are outside these safeguards.
- Commands always pin the context. An action from the "all namespaces" scope uses the selected resource's namespace.
- Before changing an existing Kubernetes resource, it is queried again and its UID is checked. This is a preventive check, **not an atomic transaction**: there is a race window between that query and the `kubectl` command.
- Drain runs `kubectl drain NODE --ignore-daemonsets --timeout=120s`. It does not use `--force`, `--delete-emptydir-data`, or `--disable-eviction`. It respects PodDisruptionBudgets and local storage safeguards.
- A failed drain may already have evicted pods and left the node cordoned. Inspect its state before retrying; there is no automatic rollback.
- A successful rollout restart means **request accepted**, not rollout complete. Check replica counts and status after refreshing.
- Built-in kubectl actions run without shell interpolation. Requests have timeouts, the UI does not block waiting for the network, and errors/warnings are displayed.
- On Unix, a timeout terminates the local process group, including credential plugins. Killing `kubectl` does not undo operations already sent to the cluster.
- `--demo` uses synthetic data and rejects all mutations, including through the web API.

The application uses your credentials' existing permissions; it does not install components, elevate privileges, or grant RBAC permissions. Depending on the operation, you need to list/read resources, read `pods/log`, modify nodes/deployments, and create `pods/eviction`, along with any controller read permissions required by `kubectl drain`. RBAC denials are shown as errors.

### Local web interface

The web interface uses compact navigation, a table-first resource view, and an
adjacent inspector, with near-black dark surfaces, neutral white/light-gray
surfaces, and a restrained indigo accent for focus, links, and charts.
The documentation uses contrasting neutral primary buttons.
Green, amber, and red retain their operational status meanings.

Use the header's **sun/moon icon** to change the web palette; its tooltip and
accessible label describe the available action.
It follows your system preference until you choose explicitly, then remembers
that choice in this browser. The button remains available while requests run.
This is independent of the TUI's `--theme` flag and the documentation website's
theme. **Web light mode is a development change and is not included in the
published v0.1.0 binary yet; build from source or wait for a new release.**

The server listens **only on `127.0.0.1`**. It validates `Host` and `Origin`, requires a random per-startup token on every API request, and does not enable CORS. Cluster resources are inserted as text, never as HTML. Static assets are embedded in the binary, with CSP and no CDNs or telemetry.

**This is not a multiuser dashboard.** Anyone or any process with access to that local port can load the page and operate using your credentials. Do not expose it through a proxy, tunnel, or port-forward, or on a shared machine. The token protects against requests from other sites, not other local users. There is no multiuser authentication, role management, or persistent audit log.

Only one backend command may run at a time per server. Up to eight reads can wait for at most 30 seconds, allowing split panes to load without overlapping execution; a full queue or expired wait returns `409`. Sensitive operations are never queued or retried: they return `409` when the backend is busy. Do not close the browser during a mutation: closing the page does not necessarily cancel the command. `Ctrl+C` on the server lets in-flight requests finish.

The web now provides API Explorer, Network/source evidence, relationship and permission reports, Job logs, reviewed scale/delete/CronJob actions, repository browsing/Git operations, bookmarks, command history, and managed PTY sessions. **Split workspaces** opens independent same-origin panes with separate navigation, scope and selection. The TUI's eleven named palettes and terminal-native shortcuts are not browser settings; web keeps its own light/dark controls.

Web starts read-only. Opt in to confirmed Kubernetes writes, Git actions and real terminals explicitly:

```bash
kube-commander --web --allow-sensitive --context staging \
  --repos-dir /path/to/local/repositories --ssh-config /path/to/ssh.json
```

Local repository/bookmark tools also work without a Kubernetes context or valid kubeconfig. Repository requests are confined to the server's `--repos-dir`; traversal, `.git` access and symlink file browsing are rejected. Git operations require `RUN`. Editing uses a managed `$EDITOR`/Vim PTY. Sessions support real keyboard input, paste, resize, ANSI colors, scrollback, interrupt and explicit close. At most eight sessions are retained, and an unmonitored session's lease expires after 45 seconds. Closing a session stops/reaps owned local processes; remote jobs and utility Pod objects can still require explicit cleanup. Browser disconnect never retries or relaunches a session.

Terminal polling/input does not wait behind the Kubernetes request gate. Web inventories still return complete responses rather than the TUI's incremental page stream; CLI commands return one result and do not have visual split panes. Command history is an in-memory troubleshooting aid, not a persistent audit trail.

## Build and install

```bash
cargo build --release
cargo install --path .
kube-commander --help
kube-commander --demo
kube-commander --web --demo
```

## Development

```bash
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
node --check web/app.js
```

Tests run offline: state modeling, command arguments and action safeguards, errors/timeouts using a fake executable, TUI navigation/rendering and the local web API, Kubernetes quantities, partial metric coverage, pagination beyond 4 MiB, and Prometheus queries against a local mock HTTP server. They neither require nor contact a cluster.

Layout: `src/model.rs` parses resources; `src/backend.rs` wraps `kubectl`; `src/app.rs` and `src/ui.rs` implement the TUI; `src/web.rs` serves the API and the assets in `web/`; `src/metrics.rs` models metrics; and `src/prometheus.rs` queries historical data. `Cargo.lock` pins dependencies.

Web appearance tokens live in `web/app.css`; the documentation shares its
palette through `docs/site.css`, with landing-page layout in `docs/landing.css`.
The local web assets are embedded at build time: rebuild after changing them.
The website and local web interface use the same self-hosted Inter variable
font, distributed under its [SIL Open Font License](docs/Inter-LICENSE.txt).
The binary embeds both the font and its license; the latter is available at
`/Inter-LICENSE.txt` on the local web server. No external font requests are made.

MIT license.

## Want to improve your career as a Cloud Engineer?

[Send me a DM on LinkedIn](https://www.linkedin.com/in/alejandrosacosta).

# Kube Commander

A Kubernetes explorer written in Rust: a two-pane TUI inspired by Midnight Commander and a local web interface. Both share the same `kubectl` backend, with Metrics Server support and optional Prometheus/Grafana integration. No CDNs, telemetry, or JavaScript dependencies.

## In action

Actual recordings of `--demo` mode using synthetic data. They do not connect to clusters or perform mutations.

**Web: overview, resource inspection, Argo sync filtering, and live and historical metrics**

![Web: cluster overview, node and pod inspection, JSON, Argo status filtering, and metrics](docs/media/web-demo.gif)

**Overview, node selection, inspector, JSON, and prepared commands**

![TUI: Overview, nodes, inspector, and kubectl command previews without execution](docs/media/tui-navigation.gif)

**Per-resource metrics and historical charts**

![TUI: metric grouping, CPU/RAM sorting, and switching charts and history windows](docs/media/tui-metrics.gif)

Read [CODE_GUIDE.md](CODE_GUIDE.md) for an English walkthrough of the code, or [ARCHITECTURE.md](ARCHITECTURE.md) for the worker, incremental loading, and safeguards.

## Quick start

Requires stable Rust and `kubectl` on your `PATH`. Demo mode does not require Kubernetes, a kubeconfig, or `kubectl`.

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

Authentication plugins must be able to run without interactive input: sign in with your provider before opening the application. The TUI shows the query or page currently loading. Overview queries multiple sources and displays them progressively: nodes and capacity first, then workloads and events. Pending panels animate; progress counts completed sources, including errors, rather than estimating a download percentage. Incomplete inventory counts are labeled `PARTIAL` and increase with each page; they do not represent cluster totals until loading finishes. This can take longer than listing nodes alone, especially with SSO. During a read, `1`-`8`, `Tab`, `c`, and `n` cancel the previous query and honor the requested navigation instead of ignoring the keys. If you press several, only the latest request is retained. Mutations are not interrupted. `Esc` cancels a read; an in-flight Prometheus HTTP request may take up to 8 s to finish. This shortcut does not cancel mutations.

## Features

| View | Inspection and actions |
|---|---|
| Overview (home) | Node/workload health, CPU/RAM usage against allocatable capacity, Warning events, and detected component hints |
| Nodes | Readiness, version, cordoned state, readable details, JSON, SSH, cordon, uncordon, and drain |
| Pods | Namespace, status, readiness, restarts, JSON, and container logs |
| Deployments | Ready/updated replicas, rollout status, JSON, and rollout restart |
| Namespaces | Listing, status, and namespace selection |
| Metrics | CPU/RAM by node, namespace, and pod; Prometheus history and a Grafana link |
| Argo | Read-only Applications sync/health, ApplicationSet controller conditions, and Workflow phases/details |
| Quotas | Namespace ResourceQuota limits and usage, structured editing, review, and guarded updates |

The TUI Overview uses health cards, capacity bars, and events grouped by reason/namespace. Each group count refers to the sample of the 20 most recent Warning events, not the cluster's historical total. Arrow keys select a group, Enter opens the warning, and F3 opens the complete JSON snapshot.

Component detection reuses scanned pods to recognize infrastructure such as KEDA, Karpenter, Cilium, Contour, Grafana, Gatekeeper, Fluent Bit, Shredder, OpenTelemetry, Node Problem Detector, and Alertmanager. Press `i` in Overview to see the complete evidence; `?` marks weaker namespace-only hints. No additional queries are made. These are not authoritative installation or health checks: renamed workloads can be missed, empty namespaces are not scanned through pods, and a selected namespace limits the evidence.

The right-hand TUI inspector defaults to a readable description with sections for identity, scheduling, capacity, containers, resource requests/limits, conditions, and labels, depending on the resource type. Container failures and unhealthy conditions are highlighted. Details are derived from the resource already loaded; opening the inspector does not issue another Kubernetes query. Press `v` to switch between the description and raw JSON, or `F3` to open the complete JSON in a full-screen viewer. TUI JSON includes syntax colors, logical line numbers, and indentation guides without changing the source document.

Search by name, namespace, status, and summary. Includes a context selector, single-namespace or all-namespace scope, manual/automatic refresh, and an error viewer. The TUI preserves selection by UID when refreshing. Switching views keeps up to four complete inactive resource lists in memory, separated by context, namespace, and resource type. Returning to a view restores its rows, filter, and selection without downloading them again. `r` forces a refresh, and automatic refresh still respects `--refresh-seconds`. During a refresh, the previous snapshot remains visible and is marked as cached; initial loads display each page as it arrives. The cache is not written to disk and is invalidated when mutations begin.

A YAML editor, utility boxes, Argo sync/submit/delete actions, and multicluster split panes are not implemented yet.

Logs are a **snapshot**, not a stream: up to 300 lines per container, with timestamps and prefixes. At most 256 KiB is requested per container; a response is limited to 4 MiB of output. Resource lists use real Kubernetes pagination with `continue` tokens: they start at 100 resources per page and reduce that size if a page exceeds 4 MiB. The complete list can exceed 4 MiB, up to 128 MiB / 100,000 resources. `managedFields` are omitted, as in a normal kubectl listing. An oversized individual response or an expired token is shown as an error. Rows already received by the TUI are retained and labeled `PARTIAL`, never presented as a complete list.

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
| `i` in Overview | Detected components and supporting evidence |
| `Tab` / `Shift+Tab` | Switch views |
| `j` / `k`, arrow keys | Select a resource |
| `g` / `G` | First / last resource |
| `/` | Filter; `Enter` finishes typing; `Esc` clears |
| `c` | Search and switch contexts |
| Typing in the context selector | Filter context names immediately; Backspace edits the filter |
| `n` | Search and select a namespace |
| `a` | All namespaces; opens Pods |
| `Enter` / `F3` | Full JSON; in Namespaces, `Enter` selects the namespace |
| `Space` / `F2` | Action menu |
| `v` | Toggle readable description / raw JSON in the TUI inspector |
| `y` / `Y` | Copy the resource name / `namespace/name` reference |
| `:` | Prepare kubectl: Describe, YAML, Watch, Top, or Logs; Enter copies |
| `x` / `u` / `d` | Cordon / uncordon / drain a node |
| `s` in Nodes | Open an embedded SSH shell through the configured route |
| `F7` / `F8` | Open/toggle focus of the lower console / new local shell tab |
| `Ctrl+PgUp` / `Ctrl+PgDn` with terminal focus | Previous / next terminal tab |
| `Ctrl+]` with terminal focus | Close the current local/SSH tab (`Ctrl+C` interrupts its command) |
| `l` | Pod logs |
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

### Tabbed local console

`F7` opens a full local `$SHELL -i` in the lower panel, or toggles focus between an existing terminal and resources. `F8` adds a local tab; up to eight local/SSH tabs can coexist. With terminal focus, `Ctrl+PgUp/PgDn` switches tabs, `Ctrl+C` interrupts the terminal command, Esc reaches terminal programs, and `Ctrl+]` closes the selected tab. Quitting the TUI closes its managed terminal sessions.

Each local tab starts with the selected context and namespace using a private temporary kubeconfig overlay merged with the original configuration. The original files are not changed and cluster credentials are not copied into the overlay. If the application is listing all namespaces, the shell starts in `default`; use `kubectl -A` explicitly. The overlay is deleted when the session is dropped.

Existing tabs retain their initial context/namespace when you change the application's selection. Labels and `KUBE_COMMANDER_CONTEXT` / `KUBE_COMMANDER_NAMESPACE` describe that initial selection, not subsequent shell changes. Startup scripts and explicit configuration/flags can override it. AWS/Azure commands use your existing CLI installations and login sessions; credentials are not inferred from component detection.

This is an unrestricted shell running with your permissions, not a Kubernetes sandbox: commands bypass the application's mutation confirmations. Do not assume closing a shell manages deliberately detached/background jobs. Automatic refresh pauses while terminal input has focus; returning to resources invalidates cached views and refreshes. The console is disabled in demo mode and is not exposed by the web API.

### Namespace ResourceQuotas

Press `7`, select a quota, and press `e`. Quotas belong to namespaces, which can each have multiple quota objects. In the TUI editor, Enter edits a value, `k` edits its key, `a` adds a limit, Delete removes a limit, and `Ctrl+U` clears the current input. `Ctrl+S` opens the review; apply only after typing the exact `namespace/name`. Esc discards the editor. The web interface provides the same limit-edit/review/confirmation workflow.

Only `spec.hard` changes; usage, scopes, and scope selectors are not edited. The backend rejects concurrent spec changes, performs a server dry-run, and uses UID/resourceVersion JSON Patch tests for the real update. There is no force overwrite. Lower limits can block new admissions without evicting existing pods. GitOps-managed quotas may be reverted: prefer editing their source in Git.

## Argo resources

Press `8` in the TUI or select **Argo** in the web sidebar. Opening this view discovers the selected context's `argoproj.io/v1alpha1` APIs, then lists supported Applications, ApplicationSets, and Workflows. It does not scan other contexts, depend on management-cluster naming conventions, or assume the `argocd` namespace. The normal namespace selector applies: choose all namespaces to include workflows stored outside `argocd`.

Applications show sync and health separately (`Synced / Healthy`, `OutOfSync / Degraded`, etc.). ApplicationSets expose their controller conditions, not an application sync status. Workflows show their reported phase; the TUI inspector includes timing, messages, template references, and up to 20 reported steps. Enter/F3 opens the full object JSON. Filter with `/` by type, name, sync/health, or workflow phase.

The TUI publishes the first page immediately and appends subsequent pages instead of waiting for the whole inventory. Page size starts at 100 objects and can shrink for oversized responses. Counts remain partial while loading; the source bar reports per-type progress. Filtering and JSON inspection work on received rows while the rest load. A later error preserves earlier pages as partial data. The web still returns one complete response per refresh.

The source bar distinguishes an API that is **not served**, an available API with **zero objects in scope**, and a failed read such as an RBAC denial. Press `i` for the complete discovery/error report. A failed discovery is not treated as absence, and mixed results are marked `PARTIAL`. API presence is not proof that its controller is healthy. This view needs API discovery access and list permission for each resource; it does not require listing CRDs. It is read-only: no sync, retry, submission, deletion, or Argo-server login is performed.

## Node SSH

The TUI opens an embedded terminal panel using the installed `ssh` or `tsh` client, keeping the context and node visible. Interactive SSH is not exposed by the web API and is disabled in `--demo`.

Keep real context names, bastions, and usernames in the private SSH configuration **outside the repository**. The application does not include company-specific routes. Kubeconfig files, SSH keys, and authentication sessions must also remain outside the repository. The optional repository-root `ssh.local.json` filename is ignored by Git, but an external file is preferred.

Create a **local** JSON file outside the repository at `~/.config/kube-commander/ssh.json` (or `$XDG_CONFIG_HOME/kube-commander/ssh.json`). It is loaded automatically on startup; `--ssh-config PATH` overrides that location. Routes must match kubeconfig context names exactly; the application does not guess production/preproduction networks or choose a bastion from a region name:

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

The Nodes table shows an **INTERNAL IP** column; the inspector lists full node addresses. Select a node and press `s`, or choose SSH from the Space action menu. The application reads that node again, verifies that its UID has not changed, and uses its fresh `InternalIP` (IPv4 preferred, otherwise IPv6). Missing or invalid addresses produce an error; it never falls back to an external address. The shell opens immediately after verification, without a typed-node-name confirmation. This read/check is not atomic with the eventual connection; host-key verification remains essential.

Type directly into the embedded shell. `Ctrl+C` interrupts the remote command, and Esc is passed through for terminal editors. Run `exit` to close the tab normally, or press **`Ctrl+]`** to disconnect locally. The lower panel resizes with the TUI and displays an agent-forwarding warning when enabled. `F7` returns focus to application navigation without disconnecting; automatic refresh pauses while the terminal is focused. Failed connections keep their terminal output visible until `Ctrl+]` closes that tab.

With `"transport": "ssh"` and a bastion, the command uses **ProxyJump** (`ssh -J user@bastion user@node-ip`), which normally does not require agent forwarding. Omit `bastion` for direct SSH. Both user fields are optional: `bastion_user` defaults to `user` when provided; if neither is set, the SSH client uses its normal configuration and login defaults, as in `ssh -J jump.example.com node-ip`. OpenSSH handles existing identities, certificates, and SSH configuration; the jump host uses your normal OpenSSH configuration.

With `"transport": "teleport"`, the command uses `tsh ssh -t [optional -A] user@bastion` to run a quoted `ssh -t user@node-ip` command remotely. Sign in with `tsh` first. Agent forwarding is **off by default** and is enabled only by `"forward_agent": true`; the inner SSH connection does not forward the agent onward. A host receiving a forwarded agent can use it while the connection is active, so enable this only for trusted bastions.

The program does not disable host-key verification, accept host keys automatically, change `~/.ssh/config`, load private keys, or modify your agent. Host-key and authentication prompts appear **inside the embedded terminal**; verify unfamiliar fingerprints through a trusted channel. For “Too many authentication failures,” select the intended identity in the appropriate SSH configuration rather than disabling verification. SSH can run arbitrary commands under your login outside the application's Kubernetes action safeguards; resource caches are invalidated when the session returns.

Do not commit corporate bastion mappings, credentials, or copied internal conversations. A repository-root `ssh.local.json` is ignored as an additional precaution; the examples above contain only placeholder hosts.

## Operations and precautions

- Every built-in mutation requires typing the exact identity: `name` for nodes, `namespace/name` for deployments and quotas. The confirmation shows the context. Commands typed in local/SSH shells are outside these safeguards.
- Commands always pin the context. An action from the "all namespaces" scope uses the selected resource's namespace.
- Before a mutation, the resource is queried again and its UID is checked. This is a preventive check, **not an atomic transaction**: there is a race window between that query and the `kubectl` command.
- Drain runs `kubectl drain NODE --ignore-daemonsets --timeout=120s`. It does not use `--force`, `--delete-emptydir-data`, or `--disable-eviction`. It respects PodDisruptionBudgets and local storage safeguards.
- A failed drain may already have evicted pods and left the node cordoned. Inspect its state before retrying; there is no automatic rollback.
- A successful rollout restart means **request accepted**, not rollout complete. Check replica counts and status after refreshing.
- Built-in kubectl actions run without shell interpolation. Requests have timeouts, the UI does not block waiting for the network, and errors/warnings are displayed.
- On Unix, a timeout terminates the local process group, including credential plugins. Killing `kubectl` does not undo operations already sent to the cluster.
- `--demo` uses synthetic data and rejects all mutations, including through the web API.

The application uses your credentials' existing permissions; it does not install components, elevate privileges, or grant RBAC permissions. Depending on the operation, you need to list/read resources, read `pods/log`, modify nodes/deployments, and create `pods/eviction`, along with any controller read permissions required by `kubectl drain`. RBAC denials are shown as errors.

### Local web interface

The server listens **only on `127.0.0.1`**. It validates `Host` and `Origin`, requires a random per-startup token on every API request, and does not enable CORS. Cluster resources are inserted as text, never as HTML. Static assets are embedded in the binary, with CSP and no CDNs or telemetry.

**This is not a multiuser dashboard.** Anyone or any process with access to that local port can load the page and operate using your credentials. Do not expose it through a proxy, tunnel, or port-forward, or on a shared machine. The token protects against requests from other sites, not other local users. There is no multiuser authentication, role management, or persistent audit log.

Only one command may run at a time per server; concurrent requests receive `409`. Do not close the browser during a mutation: closing the page does not necessarily cancel the command. `Ctrl+C` on the server lets in-flight requests finish.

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

MIT license.

## Want to improve your career as a Cloud Engineer?

[Send me a DM on LinkedIn](https://www.linkedin.com/in/alejandrosacosta).

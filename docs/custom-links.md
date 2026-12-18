# Custom links and daily operations bookmarks

Keep personal shortcuts, shared-reference URLs, and cluster dashboards in one TUI menu. Links are local bookmarks: the application neither shares them automatically nor signs in to their services.

## Create your private configuration

On macOS/Linux, the default file is `$XDG_CONFIG_HOME/kube-commander/links.json`, or `~/.config/kube-commander/links.json` when `XDG_CONFIG_HOME` is unset.

```sh
mkdir -p "${XDG_CONFIG_HOME:-$HOME/.config}/kube-commander"
vi "${XDG_CONFIG_HOME:-$HOME/.config}/kube-commander/links.json"
```

Paste or merge this example, replacing only the placeholder names and URLs you need. Preserve existing entries if the file already exists. The TUI does not create or edit this file for you.

```json
{
  "personal": [
    {
      "name": "My Jira board",
      "url": "https://jira.example.org/secure/RapidBoard.jspa?rapidView=42&quickFilter=7#"
    },
    {
      "name": "My on-call queue",
      "url": "https://servicenow.example.org/on-call"
    }
  ],
  "global": [
    { "name": "Team wiki", "url": "https://wiki.example.org/" },
    { "name": "Cloud access", "url": "https://access.example.org/dashboard" }
  ],
  "contexts": {
    "production-eu": [
      { "name": "Grafana", "url": "https://grafana.example.org/d/production-eu" },
      { "name": "Argo CD", "url": "https://argocd.example.org/applications" }
    ],
    "dev-*": [
      { "name": "Development dashboards", "url": "https://dashboards.example.org/dev" }
    ],
    "dev-local": [
      { "name": "Local application", "url": "http://localhost:8080/" }
    ]
  }
}
```

Optionally restrict the file's permissions after saving it:

```sh
chmod 600 "${XDG_CONFIG_HOME:-$HOME/.config}/kube-commander/links.json"
```

Keep internal URLs and access details outside the repository. Do not put credentials, bearer tokens, or signed access URLs in bookmarks.

Restart the TUI to load changes:

```sh
cargo run -- --context production-eu
```

To select another file, pass its actual filesystem path:

```sh
cargo run -- --links-config "$HOME/.config/kube-commander/work-links.json"
```

An absent default file means no configured bookmarks; discovered links may still be available. A missing explicit `--links-config` file, malformed JSON, unknown fields, or invalid entries stop startup with an error. There is no live reload. Files and browser openers belong to the machine running the TUI, including when that machine is remote.

## Choose the right category

| JSON field | Menu tab | Availability |
|---|---|---|
| `personal` | Personal | Your daily shortcuts, independent of the selected context |
| `global` | Global | Common/reference bookmarks, also independent of context |
| `contexts` | Cluster | Only the entries selected by the current context's exact key or matching pattern |

All three top-level fields are optional; omitted fields behave as empty collections. Each bookmark accepts only `name` and `url`. Do not add a `scope`, SSH route, or theme field to this file.

Global is a category in this local file, not a server-wide setting or a sharing mechanism. Personal and Global can contain the same URL independently. Links work without an SSH route; Argo CD bookmarks do not configure Argo authentication or infer a dashboard URL from Kubernetes resources.

### Context matching

Keys are case-sensitive and match the whole kubeconfig context name. Only `*` is a wildcard, matching zero or more characters; `?` and bracket expressions are literal.

An exact key wins over every wildcard and **replaces**, rather than extends, the wildcard's context list. In the example, `dev-local` gets its local application bookmark, not the `dev-*` dashboards. An exact empty array can intentionally suppress a wildcard's bookmarks for one context. Personal and Global entries remain available in either case.

Without an exact key, at most one pattern may match. For example, `dev-*` and `*-eu` are ambiguous for `dev-eu`; narrow the patterns or add an exact `dev-eu` entry. With no context match, Cluster has no configured context bookmarks. URLs are literal: context names and placeholders are not interpolated into them.

## Open and filter links

Return to resource navigation with **F7** if a terminal has focus, and close any form or finish filter input before using **Shift+L**.

| Key | Action |
|---|---|
| Shift+L | Open the links menu |
| Tab / Right | Next category |
| Shift+Tab / Left | Previous category |
| Typing / Backspace | Filter the current category / edit the query |
| Ctrl+U | Clear the query |
| Up / Down | Select a matching entry |
| Enter | Request opening the selected URL in the default browser |
| Esc | Close without opening |

Filtering is a case-insensitive substring search across the name, URL, and scope label. Changing categories resets the query and selection. Network opens Cluster by default; other views open the first populated category. Each split view uses its own selected context.

Opening the menu does not query Kubernetes or launch a browser, and it does not cancel an ongoing read. Entries are a snapshot: close and reopen with Shift+L after additional Network pages or Metrics results arrive. Browser execution is disabled in demo mode and is not exposed through the web API.

## Automatically discovered cluster links

In the **Network view (`0`)**, Cluster also includes root URLs from loaded Contour `projectcontour.io` HTTPProxy resources. Each entry identifies its source namespace/resource. An HTTPProxy virtual host with a TLS object produces `https://HOST/`; otherwise it produces `http://HOST/`. Hostnames with wildcards, invalid labels, or missing values are skipped and counted. Delegated proxies without their own virtual host produce no link.

Only the loaded namespace scope is considered; local text/type filters do not hide those links. A loading or incomplete inventory is marked **PARTIAL**. Configured context bookmarks take precedence over identical discovered URL strings, and repeated discovered URLs are shown once in Cluster. Personal/Global bookmarks are not removed by Cluster deduplication.

Ingress, Gateway, and HTTPRoute rows are not automatically converted to browser links. Add their known application URLs explicitly. The application does not guess service paths, DNS names, Argo CD endpoints, or management clusters, and it does not probe reachability.

A Grafana URL from an already loaded Metrics result is also included in Cluster unless that URL is already present there. Adding a Grafana bookmark alone does not configure Prometheus or fetch metrics.

## Validation and browser requirements

Configuration is strict JSON, without comments or trailing commas. The file is limited to 64 KiB; names must be nonempty plain text of at most 128 bytes, and URLs are limited to 8,192 bytes without control characters.

Use absolute `http://` or `https://` URLs, not bare domains such as `wiki.example.org`, `file://`, or `javascript:`. Embedded username/password values are rejected. Query parameters and fragments are supported, but should not contain secrets.

The browser worker passes the URL directly to macOS `open`, Unix `xdg-open`, or Windows `rundll32`, without shell evaluation. It uses your desktop's default browser and existing login session. A successful opener exit means the launch request was accepted, not that the site is healthy or authenticated. Opener failures and its ten-second timeout are reported in the TUI; page errors appear in the browser.

## Troubleshooting

| Symptom | Check |
|---|---|
| Pressing Shift+L types into a shell or edits text | Use F7 to return to resources; finish filter input or close the form first. |
| My new bookmark is missing | Check the selected file and category, clear the search with Ctrl+U, and restart after editing the file. |
| Cluster is empty | Check the selected context, exact-key spelling, and wildcard rules; Personal/Global entries are in separate tabs. |
| Multiple patterns match | Add an exact context entry or make the patterns non-overlapping. The menu will not select an arbitrary match. |
| An HTTPProxy is missing | Open Network in the correct context/namespace, wait for pages, then reopen Shift+L. Check skipped-host counts and whether the proxy has its own virtual host. |
| Grafana is missing | Load Metrics for its configured context, or add an explicit Cluster bookmark. |
| Browser launch fails on a remote/headless host | Ensure the process has a desktop browser opener there; it does not open a browser on your local laptop or create a tunnel. |
| The browser opens, but the page fails | Check VPN/DNS, service availability, and browser authentication. Bookmarks do not establish network access. |

See the [README](../README.md#local-configuration) for configuration locations and [Node SSH](../README.md#node-ssh) for the separate SSH route file.

"use strict";

const $ = (id) => document.getElementById(id);
const themeButton = $("theme-toggle");
const systemTheme = window.matchMedia("(prefers-color-scheme: light)");
const themeKey = "kube-commander-web-theme";
let selectedTheme = null;

try {
  const saved = localStorage.getItem(themeKey);
  if (saved === "dark" || saved === "light") selectedTheme = saved;
  else if (saved !== null) console.warn("Ignoring an unrecognized web theme preference.");
} catch (error) {
  console.warn("The browser could not read the web theme preference.", error);
}

function applyTheme(theme) {
  document.documentElement.dataset.theme = theme;
  const label = `Switch to ${theme === "light" ? "dark" : "light"} mode`;
  themeButton.setAttribute("aria-label", label);
  themeButton.title = label;
}

applyTheme(selectedTheme || (systemTheme.matches ? "light" : "dark"));
themeButton.hidden = false;
themeButton.addEventListener("click", () => {
  selectedTheme = document.documentElement.dataset.theme === "light" ? "dark" : "light";
  applyTheme(selectedTheme);
  try {
    localStorage.setItem(themeKey, selectedTheme);
  } catch (error) {
    console.warn("The browser could not save the web theme preference.", error);
    notice("Theme changed, but this browser could not save your preference.");
  }
});
systemTheme.addEventListener("change", (event) => {
  if (selectedTheme === null) applyTheme(event.matches ? "light" : "dark");
});

const token = document.querySelector('meta[name="kube-token"]').content;
const kinds = ["nodes", "pods", "deployments", "namespaces", "resourcequotas"];
const titles = { overview:"Overview", metrics:"Metrics", nodes: "Nodes", pods: "Pods", deployments: "Deployments", namespaces: "Namespaces", resourcequotas:"Resource quotas", argo:"Argo" };
titles.events="Events";titles.rbac="RBAC explorer";
Object.assign(titles,{explorer:"API explorer",network:"Network",repos:"Repositories",bookmarks:"Bookmarks",sessions:"Terminal sessions",commands:"Command history"});
const descriptions = {
  events:"Normal and Warning events: namespace, resource, reason and time filters.",
  rbac:"Trace subjects through bindings, roles and effective RBAC grants.",
  overview:"Cluster health, capacity and recent warning events.",
  metrics:"Live resource usage and historical cluster telemetry.",
  nodes: "Infrastructure at your fingertips.",
  pods: "Workloads, health and logs. All in one place.",
  deployments: "Keep an eye on every rollout.",
  namespaces: "Find the right space for your workloads.",
  resourcequotas: "Namespace budgets: hard limits, consumption and guarded editing.",
  argo: "Argo CD Applications and ApplicationSets, plus Argo Workflows. Read-only, discovered in the selected context.",
  explorer:"Discover built-in and custom APIs, then load their real resource inventories.",
  network:"Services, endpoints, ingress, routes, gateways and policy evidence.",
  repos:"Browse local repositories and review explicit Git operations.",
  bookmarks:"Personal browser links and configured global / context bookmarks.",
  sessions:"Explicitly managed local, SSH, exec, port-forward and utility sessions.",
  commands:"Read-only history of actual redacted backend commands.",
};
const actionInfo = {
  cordon: ["Cordon node", "Prevents new pods from being scheduled on this node."],
  uncordon: ["Uncordon node", "Allows new pods to be scheduled on this node."],
  drain: ["Drain node", "Cordons the node and evicts pods. Respects PodDisruptionBudgets and ignores DaemonSets.\nNo --force or --delete-emptydir-data. Timeout: 120 seconds.\nA failure may leave the node cordoned and some pods evicted."],
  restart: ["Restart deployment", "Requests a rolling restart. Command success means the restart was accepted, not that the rollout has completed."],
};
const state = {
  viewConfig:{views:{}}, sorts:{}, inspectorHidden:false, inspectorWidth:42,
  eventsFilter:{event_type:null,resource:null,reason:null,since_seconds:null},
  rbacSubject:{kind:"User",name:"",namespace:null,groups:[]},
  diagnosticBundle:null, utilityPresets:[], preferencesSource:null,
  context: "", namespace: null, kind: "overview", rows: [], selected: null,
  busy: false, mutating: false, demo: false, failed: false, ready: false,
  pending: null, refreshSeconds: 15, refreshed: 0,
  overview:null, metrics:null, historyRange:"1h",
  contexts:[],
  quotaRow:null,
  argoSources:[], argoPartial:false, argoTarget:null,
  allowSensitive:false, localReady:false, reposRoot:"", repo:null, directory:"",
  types:[], customType:null, discoveryContext:null, network:null,
  sessions:new Map(), activeSession:null, sessionStarting:null, split:false,
};

const identity = (r) => r.namespace ? `${r.namespace}/${r.name}` : r.name;
const target = () => ({ context: state.context, namespace: state.namespace });
const selected = () => state.rows.find((row) => row.uid === state.selected);
// Keep in step with Resource::healthy in model.rs.
const inventoryKinds = ["apps/v1/StatefulSet", "apps/v1/DaemonSet", "apps/v1/ReplicaSet", "batch/v1/Job", "v1/PersistentVolumeClaim", "v1/PersistentVolume"];
const healthy = (r) => ["Ready", "Running", "Succeeded", "Available", "Active", "Synced / Healthy", "UpToDate", "Normal", "Granted"].includes(r.status) ||
  (["Idle", "Suspended", "Bound", "Released"].includes(r.status) && inventoryKinds.includes(`${r.raw?.apiVersion}/${r.raw?.kind}`));
const resourceRef = (r) => ({ name: r.name, namespace: r.namespace, uid: r.uid, status: "", summary: "", raw: {} });

function visible() {
  const query = $("filter").value.toLowerCase();
  const rows=state.rows.filter((row) => `${identity(row)} ${row.status} ${row.summary} ${row.raw?.kind||""}`.toLowerCase().includes(query) &&
    (state.kind!=="network" || !$("network-type").value || row.raw?.kind===$("network-type").value));
  const config=configuredView();
  const sort=state.sorts[state.kind] || config?.sort;
  if (sort) {
    const column=currentColumns().find((column)=>columnHeader(column)===sort.column);
    if (column) rows.sort((a,b)=>{
      const order=numericCompare(columnValue(column,a),columnValue(column,b));
      return (sort.descending?-order:order) || identity(a).localeCompare(identity(b));
    });
    else {
      console.warn(`Saved sort column ${sort.column} is no longer available in ${state.kind}.`);
      notice(`Saved sort column ${sort.column} is no longer available; choose a visible header.`);
      delete state.sorts[state.kind];
    }
  }
  return rows;
}

const uiKey="kube-commander-web-preferences";
let preferenceError="";
try {
  const saved=localStorage.getItem(uiKey);
  if (saved) {
    const prefs=JSON.parse(saved);
    if (!prefs || typeof prefs!=="object" || Array.isArray(prefs) ||
        Object.keys(prefs).some(k=>!["sorts","inspectorHidden","inspectorWidth","source"].includes(k)) ||
        typeof prefs.inspectorHidden!=="boolean" || !Number.isInteger(prefs.inspectorWidth) ||
        prefs.inspectorWidth<20 || prefs.inspectorWidth>80 || !prefs.sorts || typeof prefs.sorts!=="object" ||
        (prefs.source!==null && (typeof prefs.source!=="string" || prefs.source.length>65536)) ||
        Object.values(prefs.sorts).some(s=>!s || typeof s.column!=="string" ||
          s.column.length>64 || typeof s.descending!=="boolean")) throw new Error("Invalid saved UI preferences");
    state.sorts=prefs.sorts;state.inspectorHidden=prefs.inspectorHidden;
    state.inspectorWidth=prefs.inspectorWidth;state.preferencesSource=prefs.source;
  }
} catch(error) {
  preferenceError=`UI preferences could not be loaded: ${error.message}`;
  console.warn(preferenceError);
}

function saveUiPreferences() {
  try {localStorage.setItem(uiKey,JSON.stringify({sorts:state.sorts,inspectorHidden:state.inspectorHidden,
    inspectorWidth:state.inspectorWidth,source:state.preferencesSource}));}
  catch(error) {console.warn("UI preferences could not be saved.",error);notice("View changed, but preferences could not be saved.");}
}
function configuredView() {
  const qualified={nodes:"v1/nodes",pods:"v1/pods",deployments:"apps/v1/deployments",
    namespaces:"v1/namespaces",resourcequotas:"v1/resourcequotas"};
  const ty=state.kind==="explorer"?state.customType:null;
  const customKey=ty?`${ty.group?`${ty.group}/`:""}${ty.version}/${ty.plural}`:null;
  return state.viewConfig?.views?.[customKey] || state.viewConfig?.views?.[qualified[state.kind]] || state.viewConfig?.views?.[state.kind];
}
function currentColumns() {return configuredView()?.columns || (["explorer","network"].includes(state.kind)?
  ["TYPE","IDENTITY","STATUS","SUMMARY"]:["IDENTITY","STATUS","SUMMARY"]);}
function columnHeader(column) {return typeof column==="string"?(column==="IDENTITY"?"NAME / NAMESPACE":column.replaceAll("_"," ")):column.name;}
function usageHeader(column) {return column==="CPU"?"CPU cores":column==="MEMORY"?"RAM MiB":columnHeader(column);}
function usageValue(column,row,namespaceGroup) {
  switch(column) {
    case "NAME":return row.name;case "NAMESPACE":return namespaceGroup?row.name:(row.namespace||"—");
    case "IDENTITY":return identity(row);case "CPU":return row.cpu_cores.toFixed(3);
    case "MEMORY":return (row.memory_bytes/1048576).toFixed(1);
    case "SAMPLE":return row.timestamp;case "WINDOW":return row.window||"—";
    default:return `${row.timestamp} ${row.window}${row.count?` · ${row.count} reported pods`:""}`;
  }
}
function pointer(value,path) {
  for (const part of path.slice(1).split("/")) {
    if (value===null || typeof value!=="object") return null;
    value=value[part.replaceAll("~1","/").replaceAll("~0","~")];
  }
  return value;
}
function columnValue(column,row) {
  if (typeof column!=="string") {
    const value=pointer(row.raw,column.path);
    return value===null || value===undefined?"-":Array.isArray(value)?"[array]":typeof value==="object"?"{object}":String(value);
  }
  const raw=row.raw;
  switch(column) {
    case "NAME":return row.name; case "IDENTITY":return identity(row);
    case "NAMESPACE":return row.namespace||"—";case "STATUS":return row.status;case "SUMMARY":return row.summary;
    case "TYPE":return raw.kind||"—";case "API_VERSION":return raw.apiVersion||"—";
    case "CREATED":return raw.metadata?.creationTimestamp||"—";
    case "AGE":return raw.metadata?.creationTimestamp && Number.isFinite(Date.parse(raw.metadata.creationTimestamp))?
      String(Math.max(0,Math.round((Date.now()-Date.parse(raw.metadata.creationTimestamp))/1000))):"—";
    case "RESTARTS":return String((raw.status?.containerStatuses||[]).reduce((n,c)=>n+(c.restartCount||0),0));
    case "READY":
      if (raw.kind==="Pod" && raw.spec?.containers) return `${(raw.status?.containerStatuses||[]).filter(c=>c.ready).length}/${raw.spec.containers.length}`;
      if (["Deployment","ReplicaSet","StatefulSet"].includes(raw.kind)) return `${raw.status?.readyReplicas||0}/${raw.spec?.replicas??1}`;
      if (raw.kind==="DaemonSet" && raw.status?.desiredNumberScheduled!==undefined) return `${raw.status.numberReady||0}/${raw.status.desiredNumberScheduled}`;
      return "-";
    case "NODE":return raw.spec?.nodeName||"—";case "VERSION":return raw.status?.nodeInfo?.kubeletVersion||"—";
    case "INTERNAL_IP":return (raw.status?.addresses||[]).filter(a=>a.type==="InternalIP").map(a=>a.address).join(", ")||"—";
    default:return "—";
  }
}
const numericCollator=new Intl.Collator(undefined,{numeric:true,sensitivity:"base"});
function numericCompare(a,b) {
  const na=Number(a),nb=Number(b);
  return a.trim() && b.trim() && Number.isFinite(na) && Number.isFinite(nb)?
    na-nb:numericCollator.compare(a,b);
}

function notice(text, isError = false) {
  $("notice").textContent = text;
  $("notice").hidden = !text;
  $("notice").classList.toggle("error", isError);
}

function setBusy(value, message) {
  state.busy = value;
  document.body.classList.toggle("busy", value);
  for (const control of document.querySelectorAll("button, select, #namespace")) {
    if (control.closest("dialog") || ["help", "full-details", "theme-toggle"].includes(control.id)) continue;
    control.disabled = value;
  }
  if (!value) {
    for (const button of document.querySelectorAll("[data-action], [data-sensitive]")) button.disabled = !sensitiveEnabled();
    if (state.kind==="repos") renderRepoControls();
    $("type-open").disabled=!$("resource-type").value;
    renderSessionControls();
  }
  if (message) $("status").textContent = message;
}

async function api(request, confirmation = null, endpoint = "/api/command", review = false) {
  const response = await fetch(endpoint, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-Kube-Token": token },
    body: JSON.stringify({ request, confirmation, ...(review?{review:true}:{}) }),
  });
  const text = await response.text();
  let data;
  try { data = JSON.parse(text); }
  catch { throw new Error(`Local server returned HTTP ${response.status}: ${text.slice(0, 1000)}`); }
  if (!response.ok) {
    const error=new Error(data.error || `HTTP ${response.status}`);
    error.status=response.status;
    throw error;
  }
  if (data.warnings?.length) notice(data.warnings.join("\n"));
  return data;
}

async function perform(message, operation) {
  if (state.busy) return;
  setBusy(true, message);
  try {
    await operation();
    state.failed = false;
  } catch (error) {
    state.failed = true;
    notice(error.message, true);
    $("status").textContent = "Request failed. Displayed data may be stale; refresh before retrying.";
  } finally { setBusy(false); }
}

function showText(title, body) {
  $("text-title").textContent = title;
  $("text-body").textContent = body;
  $("text-body").scrollTop = 0;
  if (!$("text-dialog").open) $("text-dialog").showModal();
}

function badge(row) {
  const element = document.createElement("span");
  element.className = `badge${healthy(row) ? "" : " attention"}`;
  element.textContent = row.status;
  return element;
}

function render() {
  $("events-controls").hidden=state.kind!=="events";
  $("rbac-controls").hidden=state.kind!=="rbac";
  $("utility-open").hidden=state.kind!=="pods";
  for (const kind of ["explorer","network","repos"]) $(`${kind}-controls`).hidden=state.kind!==kind;
  for (const kind of ["bookmarks","sessions","commands"]) $(`${kind}-view`).hidden=state.kind!==kind;
  $("sensitive-note").textContent=sensitiveEnabled()?
    "Sensitive operations explicitly enabled. Kubernetes writes need exact resource identity; Git / terminal starts need RUN.":
    "Sensitive operations disabled. Start the server with --allow-sensitive to enable Kubernetes writes, Git, SSH and terminals. Offline demo never permits them.";
  document.body.classList.toggle("hide-inspector",state.inspectorHidden);
  document.documentElement.style.setProperty("--inspector-width",`${state.inspectorWidth}%`);
  const filtered = visible();
  if (!filtered.some((r) => r.uid === state.selected)) state.selected = filtered[0]?.uid ?? null;
  const title=state.kind==="explorer" && state.customType?typeLabel(state.customType):titles[state.kind];
  $("page-title").replaceChildren(document.createTextNode(title));
  const dot = document.createElement("span");
  dot.className = "title-dot";
  dot.textContent = ".";
  $("page-title").append(dot);
  $("breadcrumb-kind").textContent = titles[state.kind];
  $("subtitle").textContent = descriptions[state.kind];
  const argo = $("argo-sources");
  argo.hidden = state.kind!=="argo";
  argo.replaceChildren();
  if (state.kind==="argo") {
    const sources=state.argoTarget===JSON.stringify(target())?state.argoSources:[];
    if (!sources.length) argo.append(element("p","","Argo API discovery pending or unavailable; see request errors."));
    for (const source of sources) {
      argo.append(element("p","",`${source.resource}: ${source.state==="available"?source.count:source.state==="not_served"?"not served":`UNAVAILABLE (${source.loaded} loaded)`}`));
      if (source.state==="unavailable") argo.append(element("pre","",source.reason));
    }
    argo.append(element("p","muted","Application sync/health, ApplicationSet controller conditions, and Workflow phase are distinct. Filter by Application, ApplicationSet, Workflow, OutOfSync, or Failed."));
  }
  const telemetry = ["overview","metrics"].includes(state.kind);
  const localPanel=["bookmarks","sessions","commands"].includes(state.kind);
  $("resource-stats").hidden = telemetry || localPanel;
  $("resource-explorer").hidden = telemetry || localPanel;
  $("telemetry").hidden = !telemetry;
  $("overview-view").hidden = state.kind!=="overview";
  $("metrics-view").hidden = state.kind!=="metrics";
  document.querySelectorAll("[data-kind]").forEach((button) => {
    button.classList.toggle("active", button.dataset.kind === state.kind);
    button.setAttribute("aria-current", button.dataset.kind === state.kind ? "page" : "false");
  });
  if (telemetry) { renderTelemetry(); return; }
  if (localPanel) {if (state.kind==="sessions") renderSessions(); return;}
  if (state.kind==="repos") renderRepoControls();
  if (state.kind==="network") renderNetworkEvidence();
  $("stat-total").textContent = state.rows.length;
  $("stat-healthy").textContent = state.rows.filter(healthy).length;
  $("stat-attention").textContent = state.rows.filter((r) => !healthy(r)).length;
  $("stat-scope").textContent = state.namespace || "All namespaces";
  $("resource-count").textContent = filtered.length;
  $("shown-count").textContent = `${filtered.length} of ${state.rows.length} returned resources${(state.kind==="argo" && state.argoPartial)||(state.kind==="network" && state.network?.partial)?" · PARTIAL":""}`;
  $("rows").replaceChildren();
  const columns=currentColumns();
  const header=document.createElement("tr");
  for (const column of columns) {
    const th=element("th");
    const button=element("button","column-sort",columnHeader(column));
    const sort=state.sorts[state.kind] || configuredView()?.sort;
    th.setAttribute("aria-sort",sort?.column===columnHeader(column)?(sort.descending?"descending":"ascending"):"none");
    button.title="Sort column (ascending / descending)";
    button.addEventListener("click",()=>{
      state.sorts[state.kind]={column:columnHeader(column),descending:sort?.column===columnHeader(column)?!sort.descending:false};
      saveUiPreferences();render();
    });
    th.append(button);header.append(th);
  }
  document.querySelector(".resource-panel thead").replaceChildren(header);
  for (const row of filtered) {
    const tr = document.createElement("tr");
    tr.className = `resource-row${row.uid === state.selected ? " selected" : ""}`;
    tr.setAttribute("aria-selected", String(row.uid === state.selected));
    tr.tabIndex = 0;
    const name = document.createElement("td");
    name.append(document.createTextNode(row.name));
    const namespace = document.createElement("small");
    namespace.textContent = row.namespace || "cluster-scoped";
    name.append(namespace);
    const status = document.createElement("td");
    status.append(badge(row));
    const summary = document.createElement("td");
    summary.textContent = row.summary;
    for (const column of columns) {
      if (column==="NAME" || column==="IDENTITY") tr.append(name.cloneNode(true));
      else if (column==="STATUS") tr.append(status.cloneNode(true));
      else if (column==="SUMMARY") tr.append(summary.cloneNode(true));
      else tr.append(element("td","",columnValue(column,row)));
    }
    const choose = () => { state.selected = row.uid; render(); };
    tr.addEventListener("click", choose);
    tr.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") { event.preventDefault(); choose(); inspect(); }
    });
    $("rows").append(tr);
  }
  $("empty").hidden = filtered.length > 0;
  $("empty").textContent = $("filter").value ? "No resources match your filter." : "No resources in this view.";
  document.querySelectorAll("[data-kind]").forEach((button) => {
    button.classList.toggle("active", button.dataset.kind === state.kind);
    button.setAttribute("aria-current", button.dataset.kind === state.kind ? "page" : "false");
  });
  renderInspector();
}

function renderInspector() {
  const row = selected();
  $("inspector-empty").hidden = Boolean(row);
  $("inspector-content").hidden = !row;
  if (!row) return;
  $("detail-kind").textContent = state.kind==="argo"?row.raw.kind:state.kind;
  $("detail-name").textContent = row.name;
  $("detail-status").replaceChildren(badge(row));
  $("detail-namespace").textContent = row.namespace || "Cluster-scoped";
  $("detail-context").textContent = state.context;
  $("detail-summary").textContent = row.summary;
  $("detail-json").textContent = JSON.stringify(row.raw, null, 2);
  $("actions").replaceChildren();
  const actions = state.kind === "nodes" ? ["cordon", "uncordon", "drain"] :
    state.kind === "deployments" ? ["restart"] : [];
  for (const action of actions) {
    const button = document.createElement("button");
    button.textContent = actionInfo[action][0];
    button.dataset.action = action;
    button.disabled = !sensitiveEnabled() || state.busy;
    button.title=sensitiveEnabled()?"":"Requires server --allow-sensitive; unavailable in demo.";
    if (action === "drain" || action === "restart") button.className = "risky";
    button.addEventListener("click", () => confirmAction(action));
    $("actions").append(button);
  }
  renderParityActions(row);
  if (state.kind === "pods" || state.kind === "namespaces") {
    const button = document.createElement("button");
    button.textContent = state.kind === "pods" ? "Live logs ↗" : "Use namespace ↵";
    // Live logs run beside other requests, so they stay available while busy.
    button.disabled = state.kind !== "pods" && state.busy;
    button.addEventListener("click", () => state.kind === "pods" ? openLiveLogs(row) : useNamespace(row.name));
    $("actions").append(button);
  }
  if (state.kind === "resourcequotas") {
    const button=element("button","","Edit quota limits");
    button.disabled=state.busy || !sensitiveEnabled();
    button.addEventListener("click",editQuota);
    $("actions").append(button);
  }
}

function element(tag, className = "", text = "") {
  const node=document.createElement(tag);
  node.className=className;
  node.textContent=text;
  return node;
}

const isAvailable = (section) => section?.status==="available";
const unavailableReason = (section) => section?.reason || "Loading snapshot…";

function metricCard(label, section, value, detail) {
  const card=element("article","metric-card");
  card.append(element("div","stat-label",label));
  if (isAvailable(section)) {
    card.append(element("strong","metric-value",value(section.data)));
    card.append(element("p","muted",detail(section.data)));
  } else {
    card.classList.add("metric-unavailable");
    card.append(element("strong","metric-value","N/A"));
    card.append(element("p","metric-error",unavailableReason(section)));
  }
  return card;
}

function sourceError(section) {
  const error=element("div","source-error");
  error.append(element("strong","","Metrics unavailable"));
  error.append(element("p","",unavailableReason(section)));
  return error;
}

function metricTable(headers, rows, onSort=null, sort=null) {
  const wrapper=element("div","metric-table-wrap");
  const table=element("table");
  const thead=element("thead");
  const heading=element("tr");
  headers.forEach((text)=>{
    const th=element("th");
    if (onSort) {
      const button=element("button","column-sort",text);
      button.addEventListener("click",()=>onSort(text));
      th.setAttribute("aria-sort",sort?.column===text?(sort.descending?"descending":"ascending"):"none");
      th.append(button);
    } else {th.textContent=text;}
    heading.append(th);
  });
  thead.append(heading);
  const body=element("tbody");
  rows.forEach((cells)=>{
    const row=element("tr");
    cells.forEach((text)=>row.append(element("td","",String(text))));
    body.append(row);
  });
  table.append(thead,body);
  wrapper.append(table);
  if (!rows.length) wrapper.append(element("p","empty","No samples/resources returned for this scope."));
  return wrapper;
}

function renderTelemetry() {
  if (state.kind==="overview") {
    const root=$("overview-view");
    root.replaceChildren();
    const data=state.overview;
    if (!data) { root.append(element("p","empty","Loading overview…")); return; }
    const scope=state.namespace || "all namespaces";
    root.append(element("p","telemetry-scope",`Context: ${state.context} · Workloads: ${scope} · Node usage/capacity: entire cluster`));
    const info=element("section","metric-card");
    info.append(element("h2","",`Cluster info · API server${state.demo?" · DEMO":""}`));
    for (const [label,section] of [["Cluster",data.cluster.name],["Kubernetes",data.cluster.version]]) {
      const available=isAvailable(section);
      const value=available?section.data:section.status==="loading"?"Loading…":`Unavailable: ${unavailableReason(section)}`;
      info.append(element("p",available?"":"metric-error",`${label}: ${value}`));
    }
    root.append(info);
    const cards=element("div","overview-cards");
    cards.append(
      metricCard("READY NODES",data.nodes,(d)=>`${d.ready} / ${d.total}`,(d)=>`${d.cordoned} cordoned · cluster-wide`),
      metricCard("PODS",data.pods,(d)=>String(d.total),(d)=>`${d.pending} pending · ${d.failed} failed · ${d.unhealthy} unhealthy`),
      metricCard("DEPLOYMENTS",data.deployments,(d)=>String(d.total),(d)=>`${d.progressing} progressing · ${scope}`),
      metricCard("CPU / ALLOCATABLE",data.live.total,(d)=>`${d.cpu_cores.toFixed(2)} / ${d.allocatable_cpu.toFixed(2)}`,(d)=>`${d.allocatable_cpu>0?(100*d.cpu_cores/d.allocatable_cpu).toFixed(1)+"%":"N/A"} · cores · ${d.reported_nodes} nodes`),
      metricCard("MEMORY / ALLOCATABLE",data.live.total,(d)=>`${(d.memory_bytes/1073741824).toFixed(1)} / ${(d.allocatable_memory/1073741824).toFixed(1)}`,(d)=>`${d.allocatable_memory>0?(100*d.memory_bytes/d.allocatable_memory).toFixed(1)+"%":"N/A"} · GiB · Metrics Server`),
    );
    const destinations=["nodes","pods","deployments","metrics","metrics"];
    [...cards.children].forEach((card,index)=>{
      const button=element("button","button secondary",`Open ${titles[destinations[index]]}`);
      button.addEventListener("click",()=>switchKind(destinations[index]));
      card.append(button);
    });
    root.append(cards);
    root.append(element("h2","overview-subheading","Controllers & storage"));
    const plural=(count,label)=>count?` · ${count} ${label}`:"";
    const replicas=(d)=>`${d.ready} / ${d.total-d.idle}`;
    const replicaDetail=(d)=>d.total?`ready${plural(d.degraded,"degraded")}${plural(d.idle,"idle")} · ${scope}`:`none · ${scope}`;
    const inventory=element("div","overview-cards");
    inventory.append(
      metricCard("STATEFULSETS",data.statefulsets,replicas,replicaDetail),
      metricCard("DAEMONSETS",data.daemonsets,replicas,replicaDetail),
      metricCard("REPLICASETS",data.replicasets,replicas,replicaDetail),
      metricCard("JOBS",data.jobs,(d)=>String(d.total),(d)=>d.total?`${d.active} active · ${d.succeeded} complete · ${d.failed} failed${plural(d.suspended,"suspended")} · ${scope}`:`none · ${scope}`),
      metricCard("PERSISTENT VOLUME CLAIMS",data.volume_claims,(d)=>`${d.bound} / ${d.total}`,(d)=>`bound${plural(d.pending,"pending")}${plural(d.lost,"lost")} · ${scope}`),
      metricCard("PERSISTENT VOLUMES",data.volumes,(d)=>`${d.bound} / ${d.total}`,(d)=>`bound${plural(d.available,"available")}${plural(d.pending,"pending")}${plural(d.released,"released")}${plural(d.failed,"failed")} · cluster-wide`),
    );
    const attention=[
      (d)=>d.degraded>0,(d)=>d.degraded>0,(d)=>d.degraded>0,
      (d)=>d.failed>0,(d)=>d.pending+d.lost>0,(d)=>d.failed>0,
    ];
    const sources=[data.statefulsets,data.daemonsets,data.replicasets,data.jobs,data.volume_claims,data.volumes];
    [...inventory.children].forEach((card,index)=>{
      if (isAvailable(sources[index]) && attention[index](sources[index].data)) card.classList.add("metric-attention");
      const button=element("button","button secondary",`Open ${dashboardTypes[index].kind}s`);
      button.addEventListener("click",()=>openType(dashboardTypes[index]));
      card.append(button);
    });
    root.append(inventory);
    const components=element("section","metric-card");
    components.append(element("h2","","Detected components"));
    components.append(element("p","muted",`Heuristic signals from scanned pods · ${scope}. Not an installation or health guarantee. Namespace hints are marked ?. Empty namespaces and CRDs are not queried; Heptio is a legacy name/vendor hint.`));
    if (isAvailable(data.components)) {
      if (data.components.data.length) {
        components.append(metricTable(["COMPONENT","SIGNAL","EVIDENCE"],data.components.data.map((component)=>[
          component.name+(component.signal==="namespace_hint"?"?":""),
          component.signal==="namespace_hint"?"Namespace hint":"Workload signal",
          component.evidence.join(" · "),
        ])));
      } else {
        components.append(element("p","muted","No matching signals in the scanned pods. This does not prove absence."));
      }
    } else {
      components.append(sourceError(data.components));
    }
    root.append(components);
    for (const [label,section] of [["Node samples",data.live.nodes],["Pod samples",data.live.pods]]) {
      if (!isAvailable(section)) {
        const note=sourceError(section);
        note.prepend(element("div","source-label",label));
        root.append(note);
      }
    }
    const summary=element("div","metrics-controls history-heading");
    summary.append(element("h2","","Recent warning events"));
    const inspectButton=element("button","button secondary","Inspect snapshot");
    inspectButton.addEventListener("click",inspect);
    summary.append(inspectButton);
    root.append(summary);
    if (isAvailable(data.events)) {
      root.append(metricTable(["TIME","NAMESPACE / OBJECT","REASON","MESSAGE"],data.events.data.map((event)=>[
        event.timestamp,`${event.namespace}/${event.object}`,event.reason,event.message,
      ])));
    } else { root.append(sourceError(data.events)); }
    return;
  }
  if (state.kind!=="metrics") return;
  const snapshot=state.metrics;
  $("live-metrics").replaceChildren();
  $("history-charts").replaceChildren();
  $("grafana-link").hidden=true;
  if (!snapshot) {
    $("live-metrics").append(element("p","empty","Loading metrics…"));
    return;
  }
  const group=$("metrics-group").value;
  const section=group==="nodes"?snapshot.live.nodes:snapshot.live.pods;
  if (isAvailable(section)) {
    let rows=section.data.map((row)=>({...row}));
    if (group==="namespaces") {
      const groups=new Map();
      for (const row of rows) {
        const name=row.namespace;
        const total=groups.get(name) || {name,namespace:null,cpu_cores:0,memory_bytes:0,timestamp:"Reported pods only",window:"",count:0};
        total.cpu_cores+=row.cpu_cores;
        total.memory_bytes+=row.memory_bytes;
        total.count+=1;
        groups.set(name,total);
      }
      rows=[...groups.values()];
    }
    const query=$("metrics-filter").value.toLowerCase();
    rows=rows.filter((row)=>identity(row).toLowerCase().includes(query));
    const key=`metrics/${group}`,config=state.viewConfig?.views?.[key];
    const columns=config?.columns||["IDENTITY","CPU","MEMORY",{name:"SAMPLE TIME / WINDOW"}];
    const sort=state.sorts[key] || config?.sort || {column:$("metrics-sort").value==="memory_bytes"?"RAM MiB":"CPU cores",descending:true};
    const column=columns.find(c=>usageHeader(c)===sort.column);
    if (column) rows.sort((a,b)=>{
      const comparison=column==="CPU"?a.cpu_cores-b.cpu_cores:column==="MEMORY"?a.memory_bytes-b.memory_bytes:
        numericCompare(usageValue(column,a,group==="namespaces"),usageValue(column,b,group==="namespaces"));
      return (sort.descending?-comparison:comparison)||identity(a).localeCompare(identity(b));
    });
    $("live-metrics").append(metricTable(columns.map(usageHeader),
      rows.map(row=>columns.map(c=>usageValue(c,row,group==="namespaces"))),header=>{
        state.sorts[key]={column:header,descending:sort.column===header?!sort.descending:false};
        saveUiPreferences();renderTelemetry();
      },sort));
    $("live-metrics").append(element("p","telemetry-scope",
      "Metrics Server reports CPU averaged over each sample window and memory working set. Missing/pending pods may have no sample; namespace sums include only reported pods."));
  } else { $("live-metrics").append(sourceError(section)); }
  const history=snapshot.history;
  $("history-range").value=history.range;
  if (history.grafana_url) {
    $("grafana-link").href=history.grafana_url;
    $("grafana-link").hidden=false;
  }
  if (!isAvailable(history.series)) {
    $("history-charts").append(sourceError(history.series));
  } else {
    history.series.data.forEach((series)=>$("history-charts").append(historyChart(series,history.range)));
  }
}

function historyChart(series, range) {
  const card=element("article","history-card");
  const heading=element("div","chart-heading");
  heading.append(element("h3","",series.label));
  const query=element("button","text-button","View query ↗");
  query.addEventListener("click",()=>showText(`${series.label} · PromQL`,series.query));
  heading.append(query);
  card.append(heading);
  if (!isAvailable(series.samples)) { card.append(sourceError(series.samples)); return card; }
  const points=series.samples.data;
  const finite=points.filter((p)=>p.value!==null);
  if (!finite.length) { card.append(element("p","metric-error","No finite samples.")); return card; }
  const latest=finite[finite.length-1];
  card.append(element("div","chart-value",`${latest.value.toFixed(2)} ${series.unit}`));
  const width=540,height=170,padding=12;
  const minimum=Math.min(0,...finite.map((p)=>p.value));
  const maximum=Math.max(minimum+1,...finite.map((p)=>p.value));
  const start=points[0].timestamp,end=points[points.length-1].timestamp;
  const x=(timestamp)=>padding+(timestamp-start)/Math.max(1,end-start)*(width-2*padding);
  const y=(value)=>height-padding-(value-minimum)/(maximum-minimum)*(height-2*padding);
  const ns="http://www.w3.org/2000/svg";
  const svg=document.createElementNS(ns,"svg");
  svg.setAttribute("viewBox",`0 0 ${width} ${height}`);
  svg.setAttribute("role","img");
  svg.setAttribute("aria-label",`${series.label} over ${range}, unit ${series.unit}. Missing samples are gaps.`);
  svg.classList.add("metric-chart");
  for (let i=0;i<4;i++) {
    const line=document.createElementNS(ns,"line");
    line.setAttribute("x1","0");line.setAttribute("x2",String(width));
    line.setAttribute("y1",String(padding+i*(height-2*padding)/3));
    line.setAttribute("y2",line.getAttribute("y1"));
    svg.append(line);
  }
  let path="",connected=false,previous=null;
  const step=({"1h":3600,"6h":21600,"24h":86400}[range])/120;
  for (const point of points) {
    if (point.value===null) { connected=false;previous=point.timestamp;continue; }
    if (previous!==null && point.timestamp-previous>step*1.5) connected=false;
    path+=`${connected?"L":"M"}${x(point.timestamp).toFixed(2)},${y(point.value).toFixed(2)} `;
    connected=true;
    previous=point.timestamp;
    const circle=document.createElementNS(ns,"circle");
    circle.setAttribute("cx",String(x(point.timestamp)));
    circle.setAttribute("cy",String(y(point.value)));
    circle.setAttribute("r","2");
    const title=document.createElementNS(ns,"title");
    title.textContent=`${new Date(point.timestamp*1000).toLocaleString()}: ${point.value.toFixed(3)} ${series.unit}`;
    circle.append(title);
    svg.append(circle);
  }
  const line=document.createElementNS(ns,"path");
  line.setAttribute("d",path);
  svg.append(line);
  card.append(svg);
  const scale=element("div","chart-scale");
  scale.append(element("span","",new Date(start*1000).toLocaleTimeString()),element("span","",`${minimum.toFixed(1)} – ${maximum.toFixed(1)} ${series.unit}`),element("span","",new Date(end*1000).toLocaleTimeString()));
  card.append(scale);
  return card;
}

async function fetchRows() {
  if (state.kind==="commands") {
    const data=await localApi({op:"command_log"});
    if (data.type!=="commands") throw new Error("Unexpected command history response");
    $("command-history").replaceChildren(metricTable(["TIME","COMMAND (REDACTED)","STATE","DURATION"],
      data.commands.map(entry=>[entry.time,entry.command,entry.state,entry.duration_ms==null?"—":`${entry.duration_ms} ms`])));
  } else if (state.kind==="bookmarks") {
    await loadBookmarks();
  } else if (state.kind==="sessions") {
    renderSessions();
  } else if (state.kind==="repos") {
    await browseRepos();
  } else if (state.kind==="explorer") {
    if (state.discoveryContext!==state.context || !state.types.length) await discoverTypes();
    if (state.customType) {
      const data=await api({op:"custom",target:target(),resource_type:state.customType});
      if (data.type!=="rows") throw new Error("Unexpected custom resource response");
      state.rows=data.rows;
      if (data.views) state.viewConfig=data.views;
    }
  } else if (state.kind==="network") {
    const data=await api({op:"network",target:target()});
    if (data.type!=="network") throw new Error("Unexpected network inventory response");
    state.network=data;state.rows=data.rows;
  } else if (state.kind==="overview") {
    const data=await api({op:"overview",target:target()});
    state.overview=data.overview;
  } else if (state.kind==="metrics") {
    const data=await api({op:"metrics",target:target(),range:state.historyRange});
    state.metrics=data.metrics;
  } else {
    let request={op:"fetch",target:target(),kind:state.kind};
    if (state.kind==="events") request={op:"events",target:target(),filter:state.eventsFilter};
    if (state.kind==="rbac") {
      if (!state.rbacSubject.name.trim()) throw new Error("Enter a subject in the RBAC explorer, then choose Trace access.");
      request={op:"rbac",target:target(),subject:state.rbacSubject};
    }
    const data = await api(request);
    state.rows = data.rows;
    if (data.views) state.viewConfig=data.views;
    if (state.kind==="argo") {
      state.argoSources=data.sources;
      state.argoPartial=data.partial;
      state.argoTarget=JSON.stringify(target());
    }
  }
  state.refreshed = Date.now();
  render();
  $("status").textContent = state.demo ? "Offline demo · no cluster contacted" : state.kind==="network" && state.network?.partial?
    "Network PARTIAL · see source evidence":state.kind==="argo" && state.argoPartial ? "Argo PARTIAL · some resource types unavailable; see API discovery details" : `Connected to ${state.context}`;
  $("updated").textContent = `Updated ${new Date().toLocaleTimeString()}`;
}

async function refresh() {
  await perform("Refreshing resources…", async () => {
    notice("");
    if (!state.ready && !["repos","bookmarks","sessions","commands"].includes(state.kind)) { await bootstrap(); }
    else {
      if (!state.localReady) await loadLocalBootstrap();
      await fetchRows();
    }
  });
}

async function switchKind(kind) {
  if (state.busy || state.kind === kind) return;
  if (!state.ready && !["repos","bookmarks","sessions","commands"].includes(kind)) {
    notice("Choose / reconnect a cluster first. Local repositories and bookmarks do not require a cluster.",true);return;
  }
  state.kind = kind;
  state.argoSources=[];
  state.argoPartial=false;
  if (kind==="network") state.network=null;
  state.rows = [];
  state.overview=null;
  state.metrics=null;
  state.selected = null;
  $("filter").value = "";
  render();
  await refresh();
}

async function useNamespace(namespace) {
  if (state.busy || !state.ready) return;
  state.namespace = namespace || null;
  state.network=null;
  $("namespace").value = state.namespace || "";
  state.rows = [];
  state.overview=null;
  state.metrics=null;
  state.selected = null;
  $("filter").value = "";
  render();
  await refresh();
}

function inspect() {
  if (state.kind==="repos") {void openRepoSelection();return;}
  if (state.kind==="overview" || state.kind==="metrics") {
    const snapshot=state.kind==="overview"?state.overview:state.metrics;
    if (snapshot) showText(`${titles[state.kind]} snapshot`,JSON.stringify(snapshot,null,2));
    return;
  }
  const row = selected();
  if (!row) return;
  if (state.kind === "namespaces") { void useNamespace(row.name); return; }
  showText(identity(row), JSON.stringify(row.raw, null, 2));
}

function confirmAction(action) {
  const row = selected();
  if (!row || state.busy || !sensitiveEnabled()) return;
  const valid = state.kind === "nodes" ? ["cordon", "uncordon", "drain"] : state.kind === "deployments" ? ["restart"] : [];
  if (!valid.includes(action)) return;
  state.pending = { row: structuredClone(row), target: target(), kind: state.kind, action };
  $("confirm-title").textContent = actionInfo[action][0];
  $("confirm-explanation").textContent = actionInfo[action][1];
  $("confirm-context").textContent = state.context;
  $("confirm-resource").textContent = `${state.kind} / ${identity(row)}`;
  $("confirm-expected").textContent = identity(row);
  $("confirm-input").value = "";
  $("confirm-action").disabled = true;
  $("confirm-dialog").showModal();
  $("confirm-input").focus();
}

function addQuotaEntry(key="",value="") {
  const row=element("tr");
  for (const [label,text] of [["Resource key",key],["Hard limit",value]]) {
    const cell=element("td");
    const input=element("input");
    input.value=text;
    input.maxLength=256;
    input.setAttribute("aria-label",label);
    cell.append(input);
    row.append(cell);
  }
  row.append(element("td","",state.quotaRow.raw.status?.used?.[key] ?? "Not reported"));
  const cell=element("td");
  const remove=element("button","button secondary","Remove");
  remove.addEventListener("click",()=>row.remove());
  cell.append(remove);
  row.append(cell);
  $("quota-entries").append(row);
}

function editQuota() {
  const row=selected();
  if (!row || state.kind!=="resourcequotas" || state.busy || !sensitiveEnabled()) return;
  state.quotaRow=structuredClone(row);
  $("quota-target").textContent=`Context: ${state.context} · Quota: ${identity(row)}`;
  $("quota-entries").replaceChildren();
  $("quota-error").textContent=!sensitiveEnabled()?"Sensitive operations disabled.":"";
  $("quota-review").disabled=!sensitiveEnabled();
  for (const [key,value] of Object.entries(row.raw.spec?.hard ?? {})) addQuotaEntry(key,value);
  $("quota-dialog").showModal();
}

function reviewQuota() {
  if (!state.quotaRow || !sensitiveEnabled()) return;
  const hard=Object.create(null);
  for (const row of $("quota-entries").rows) {
    const [keyInput,valueInput]=row.querySelectorAll("input");
    const key=keyInput.value, value=valueInput.value;
    if (!key || !value || Object.hasOwn(hard,key)) {
      $("quota-error").textContent="Every resource key must be unique and have a quantity.";
      return;
    }
    hard[key]=value;
  }
  if (!Object.keys(hard).length) { $("quota-error").textContent="Keep at least one hard limit."; return; }
  const row=state.quotaRow;
  const old=row.raw.spec?.hard ?? {};
  const keys=[...new Set([...Object.keys(old),...Object.keys(hard)])].sort();
  state.pending={row,target:target(),kind:"resourcequotas",action:"quota",hard};
  $("quota-dialog").close();
  $("confirm-title").textContent="Update namespace quota";
  $("confirm-explanation").textContent="Only spec.hard changes. GitOps may revert this edit. Server dry-run validates before applying.\n\n"+
    keys.map((key)=>`${key}: ${old[key] ?? "(none)"} -> ${hard[key] ?? "(removed)"}`).join("\n");
  $("confirm-context").textContent=state.context;
  $("confirm-resource").textContent=identity(row);
  $("confirm-expected").textContent=identity(row);
  $("confirm-input").value="";
  $("confirm-action").disabled=true;
  $("confirm-dialog").showModal();
  $("confirm-input").focus();
}

$("quota-add").addEventListener("click",()=>addQuotaEntry());
$("quota-cancel").addEventListener("click",()=>$("quota-dialog").close());
$("quota-review").addEventListener("click",reviewQuota);

async function mutate() {
  const pending = state.pending;
  if (!pending || state.busy || $("confirm-input").value !== (pending.expected??identity(pending.row)) ||
      (!pending.uiOnly && !sensitiveEnabled())) return;
  const confirmation = $("confirm-input").value;
  $("confirm-dialog").close();
  state.pending = null;
  state.mutating = true;
  await perform("Operation running. Do not close this page…", async () => {
    notice("");
    if (pending.execute) {await pending.execute(confirmation);return;}
    if (pending.request) {
      const data=await api(pending.request,confirmation);
      if (data.type!=="mutated") throw new Error("Unexpected change response; inspect fresh state before retrying.");
      showText("Change accepted · verify refreshed state",data.text);
      await fetchRows();
      return;
    }
    const data = await api(pending.action==="quota" ? {
      op:"update_quota",target:pending.target,resource:pending.row,hard:pending.hard,
    } : {
      op: "mutate", target: pending.target, kind: pending.kind, resource: pending.row, action: pending.action,
    }, confirmation);
    showText("Command completed · inspect the refreshed state", `${data.text}\n\n${pending.action==="quota"?"Quota limits updated; usage is reported by the quota controller.":actionInfo[pending.action][1]}`);
    await fetchRows();
  });
  state.mutating = false;
}

// Live logs: the server follows `kubectl logs` and keeps a bounded buffer;
// the browser polls for new lines and applies filter, search and pause locally.
const LOG_LIMIT = 5000;
const liveLog = { id: null, row: null, target: null, lines: [], last: 0, timer: null, generation: 0,
  pausedAt: null, waiting: 0, hit: -1, status: null, info: null, dirty: false };

function podContainers(raw) {
  const spec = raw?.spec || {};
  return [["initContainers", "init"], ["containers", "app"], ["ephemeralContainers", "ephemeral"]]
    .flatMap(([field, kind]) => (spec[field] || []).map((c) => ({ name: c.name, kind })));
}

function logResource(row) {
  // Only the container names are sent; the server validates the choice.
  const names = (field) => (row.raw?.spec?.[field] || []).map((c) => ({ name: c.name }));
  return { name: row.name, namespace: row.namespace, uid: row.uid, status: "", summary: "",
    raw: { kind: "Pod", spec: { initContainers: names("initContainers"), containers: names("containers"),
      ephemeralContainers: names("ephemeralContainers") } } };
}

function logKeeps(filter, line) {
  const hay = `${line.text}\u0000${line.container || ""}`.toLowerCase();
  return filter.split(/\s+/).filter(Boolean).every((term) => {
    const exclude = term.startsWith("!");
    const needle = (exclude ? term.slice(1) : term).toLowerCase();
    return !needle || hay.includes(needle) !== exclude;
  });
}

const logText = (line) => $("log-timestamps").checked ? line.text
  : line.text.replace(/^\d{4}-\d\d-\d\dT\S+Z /, "");

function logStatusText() {
  const status = liveLog.status || { state: "connecting" };
  const limit = liveLog.pausedAt ?? Infinity;
  const shown = liveLog.lines.filter((l) => l.seq <= limit && logKeeps($("log-filter").value, l)).length;
  const parts = [];
  let kind = "";
  if (status.state === "failed") { parts.push(`FAILED · ${status.detail}`); kind = "attention"; }
  else if (liveLog.pausedAt !== null) {
    parts.push(`PAUSED · ${liveLog.waiting} new lines waiting`); kind = "attention";
  } else if (status.state === "live") { parts.push("● LIVE · following"); kind = "live"; }
  else parts.push(status.state.toUpperCase());
  parts.push(`${shown} of ${liveLog.lines.length} buffered lines shown`);
  const info = liveLog.info;
  if (info?.dropped) parts.push(`${info.dropped} older lines dropped (keeps ${info.limits.lines} lines / ${Math.round(info.limits.bytes / 1048576)} MiB)`);
  if (info?.cut) parts.push(`${info.cut} lines cut at ${info.limits.line_bytes / 1024} KiB`);
  $("log-status").textContent = parts.join(" · ");
  $("log-status").className = kind;
  $("log-pause").textContent = liveLog.pausedAt === null ? "Pause" : "Resume";
}

function renderLogLines() {
  const body = $("log-body");
  const filter = $("log-filter").value;
  const search = $("log-search").value;
  const limit = liveLog.pausedAt ?? Infinity;
  const shown = liveLog.lines.filter((l) => l.seq <= limit && logKeeps(filter, l));
  const pattern = search ? new RegExp(search.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "gi") : null;
  const fragment = document.createDocumentFragment();
  let matches = 0;
  for (const line of shown) {
    const text = logText(line);
    const row = element("span", /\b(ERROR|FATAL|PANIC)\b/i.test(text) ? "log-line error" : "log-line");
    row.dataset.seq = String(line.seq);
    if (line.container) row.append(element("span", "log-container", `[${line.container}] `));
    let at = 0;
    let hit = false;
    if (pattern) {
      for (const match of text.matchAll(pattern)) {
        row.append(document.createTextNode(text.slice(at, match.index)), element("mark", "", match[0]));
        at = match.index + match[0].length;
        hit = true;
      }
    }
    row.append(document.createTextNode(text.slice(at)));
    if (line.cut) row.append(element("span", "log-cut", " …[cut]"));
    if (hit) { row.classList.add("log-match"); matches += 1; }
    fragment.append(row);
  }
  if (!shown.length) {
    const failed = liveLog.status?.state === "failed";
    fragment.append(element("span", "log-empty", failed ? (liveLog.info?.stderr || liveLog.status.detail)
      : liveLog.lines.length ? "No buffered line matches the filter." : "Waiting for log lines…"));
  }
  const follow = liveLog.pausedAt === null;
  body.replaceChildren(fragment);
  if (follow) body.scrollTop = body.scrollHeight;
  liveLog.dirty = false;
  if (liveLog.hit >= matches) liveLog.hit = -1;
  $("log-matches").textContent = search ? `${liveLog.hit < 0 ? "–" : liveLog.hit + 1} of ${matches}` : "";
  if (liveLog.hit >= 0) body.querySelectorAll(".log-match")[liveLog.hit]?.classList.add("current");
  logStatusText();
}

function pauseLogs() {
  if (liveLog.pausedAt === null) { liveLog.pausedAt = liveLog.last; liveLog.waiting = 0; }
}

function resumeLogs() {
  liveLog.pausedAt = null; liveLog.waiting = 0; liveLog.hit = -1;
  renderLogLines();
}

function jumpLog(older) {
  const marks = [...$("log-body").querySelectorAll(".log-match")];
  if (!marks.length) { liveLog.hit = -1; $("log-matches").textContent = "0 matches"; return; }
  pauseLogs();
  liveLog.hit = liveLog.hit < 0 ? marks.length - 1
    : older ? (liveLog.hit - 1 + marks.length) % marks.length : (liveLog.hit + 1) % marks.length;
  for (const mark of marks) mark.classList.remove("current");
  marks[liveLog.hit].classList.add("current");
  marks[liveLog.hit].scrollIntoView({ block: "center" });
  $("log-matches").textContent = `${liveLog.hit + 1} of ${marks.length}`;
  logStatusText();
}

async function stopLiveLogs() {
  clearTimeout(liveLog.timer);
  liveLog.generation += 1;
  const id = liveLog.id;
  liveLog.id = null;
  if (id) { try { await localApi({ op: "log_stop", id }); } catch { /* lease expiry also stops it */ } }
}

function acceptLogs(data) {
  liveLog.info = data;
  liveLog.status = data.status;
  if (data.lines.length) {
    liveLog.lines.push(...data.lines);
    if (liveLog.lines.length > LOG_LIMIT) liveLog.lines.splice(0, liveLog.lines.length - LOG_LIMIT);
    liveLog.last = data.lines[data.lines.length - 1].seq;
    if (liveLog.pausedAt === null) liveLog.dirty = true;
    else liveLog.waiting += data.lines.length;
  }
  if (liveLog.dirty) renderLogLines(); else logStatusText();
}

async function pollLiveLogs(generation) {
  if (generation !== liveLog.generation || !liveLog.id) return;
  let delay = 1000;
  try {
    const data = await localApi({ op: "log_poll", id: liveLog.id, after: liveLog.last });
    if (generation !== liveLog.generation) return;
    acceptLogs(data);
    if (data.more) delay = 50;
    else if (!["connecting", "live"].includes(data.status.state)) return;
  } catch (error) {
    if (generation !== liveLog.generation) return;
    liveLog.status = { state: "failed", detail: error.message };
    logStatusText();
    return;
  }
  liveLog.timer = setTimeout(() => void pollLiveLogs(generation), delay);
}

async function startLiveLogs(container) {
  await stopLiveLogs();
  const generation = liveLog.generation;
  Object.assign(liveLog, { lines: [], last: 0, pausedAt: null, waiting: 0, hit: -1, status: null, info: null });
  renderLogLines();
  try {
    const data = await localApi({ op: "log_start", target: liveLog.target, resource: logResource(liveLog.row),
      container: container || null, tail: 200 });
    if (generation !== liveLog.generation) { void localApi({ op: "log_stop", id: data.id }).catch(() => {}); return; }
    liveLog.id = data.id;
    $("log-title").textContent = data.label;
    $("log-container").value = data.container || "";
    acceptLogs(data);
    renderLogLines();
    liveLog.timer = setTimeout(() => void pollLiveLogs(generation), data.more ? 50 : 1000);
  } catch (error) {
    liveLog.status = { state: "failed", detail: error.message };
    renderLogLines();
  }
}

function openLiveLogs(row = selected()) {
  if (!row || state.kind !== "pods") return;
  liveLog.row = row;
  liveLog.target = target();
  const select = $("log-container");
  select.replaceChildren(element("option", "", "All containers"));
  select.firstChild.value = "";
  for (const container of podContainers(row.raw)) {
    const option = element("option", "", container.kind === "app" ? container.name : `${container.name} (${container.kind})`);
    option.value = container.name;
    select.append(option);
  }
  $("log-title").textContent = `${identity(row)} · connecting…`;
  if (!$("log-dialog").open) $("log-dialog").showModal();
  $("log-filter").focus();
  void startLiveLogs(null);
  $("status").textContent = "Live logs open · the stream stops when the dialog closes";
}

$("log-container").addEventListener("change", () => void startLiveLogs($("log-container").value));
$("log-reconnect").addEventListener("click", () => void startLiveLogs($("log-container").value));
$("log-pause").addEventListener("click", () => liveLog.pausedAt === null ? (pauseLogs(), logStatusText()) : resumeLogs());
$("log-filter").addEventListener("input", () => { liveLog.hit = -1; renderLogLines(); });
$("log-search").addEventListener("input", () => { liveLog.hit = -1; renderLogLines(); });
$("log-search").addEventListener("keydown", (event) => { if (event.key === "Enter") { event.preventDefault(); jumpLog(event.shiftKey); } });
$("log-prev").addEventListener("click", () => jumpLog(true));
$("log-next").addEventListener("click", () => jumpLog(false));
for (const id of ["log-wrap", "log-timestamps"]) $(id).addEventListener("change", () => {
  $("log-body").classList.toggle("wrap", $("log-wrap").checked); renderLogLines();
});
$("log-body").addEventListener("wheel", (event) => { if (event.deltaY < 0) { pauseLogs(); logStatusText(); } }, { passive: true });
$("log-body").addEventListener("keydown", (event) => {
  if (["ArrowUp", "PageUp", "Home"].includes(event.key)) { pauseLogs(); logStatusText(); }
  else if (event.key === "End") resumeLogs();
});
$("log-close").addEventListener("click", () => $("log-dialog").close());
$("log-dialog").addEventListener("close", () => {
  void stopLiveLogs();
  $("status").textContent = "Live logs closed · kubectl stopped";
});

async function bootstrap() {
  await loadLocalBootstrap();
  const data = await api({ op: "bootstrap", preferred: null });
  state.context = data.current;
  state.namespace = data.namespace;
  state.demo = data.demo;
  state.allowSensitive=data.allow_sensitive===true;
  state.reposRoot=data.repos_root||"";
  state.refreshSeconds = data.refresh_seconds;
  state.contexts=data.contexts;
  state.viewConfig=data.views;
  state.utilityPresets=data.presets;
  if (state.demo && !state.rbacSubject.name) {state.rbacSubject.name="alice";$("rbac-name").value="alice";}
  if (state.preferencesSource!==null) {
    try {
      const config=await api({op:"view_config",reload:false,source:state.preferencesSource});
      state.viewConfig=config.views;
    } catch(error) {
      if (error.status!==400) throw error;
      preferenceError=`Saved view configuration rejected; previous configuration retained: ${error.message}`;
      state.preferencesSource=null;console.warn(preferenceError);
    }
  }
  $("context").replaceChildren();
  if (!data.current) {
    const placeholder=element("option","","Choose a context…");
    placeholder.value="";
    placeholder.disabled=true;
    $("context").append(placeholder);
  }
  for (const context of data.contexts) {
    const option = document.createElement("option");
    option.value = context;
    option.textContent = context;
    $("context").append(option);
  }
  $("context").value = state.context;
  $("namespace").value = state.namespace || "";
  $("mode").textContent = state.demo ? "OFFLINE DEMO" : "LIVE / KUBECTL";
  $("mode").classList.toggle("demo", state.demo);
  if (state.context) {
    state.ready=true;
    await fetchRows();
    if (preferenceError) notice(preferenceError,true);
  } else {
    state.ready=false;
    $("status").textContent="Choose a context · no cluster contacted";
    populateInitialContexts();
    $("context-dialog").showModal();
    $("context-search").focus();
  }
}

function populateInitialContexts() {
  const query=$("context-search").value.toLowerCase();
  $("initial-context").replaceChildren();
  for (const context of state.contexts.filter((c)=>c.toLowerCase().includes(query))) {
    const option=element("option","",context);
    option.value=context;
    $("initial-context").append(option);
  }
  $("initial-context").selectedIndex=-1;
  $("connect-context").disabled=true;
}

async function connectInitialContext() {
  const context=$("initial-context").value;
  if (!context || state.busy) return;
  state.context=context;
  $("context").value=context;
  state.ready=true;
  $("context-dialog").close();
  await refresh();
}

$("context-search").addEventListener("input",populateInitialContexts);
$("initial-context").addEventListener("change",()=>{$("connect-context").disabled=!$("initial-context").value;});
$("initial-context").addEventListener("dblclick",connectInitialContext);
$("initial-context").addEventListener("keydown",(event)=>{if(event.key==="Enter")void connectInitialContext();});
$("connect-context").addEventListener("click",connectInitialContext);
$("local-tools").addEventListener("click",()=>{
  $("context-dialog").close();void switchKind("repos");
});
$("cluster-connect").addEventListener("click",()=>perform("Loading cluster contexts…",bootstrap));
$("context-dialog").addEventListener("cancel",(event)=>{if(!state.ready)event.preventDefault();});
$("filter").addEventListener("input", render);
$("metrics-group").addEventListener("change",renderTelemetry);
$("metrics-sort").addEventListener("change",()=>{
  const key=`metrics/${$("metrics-group").value}`;
  state.sorts[key]={column:$("metrics-sort").value==="memory_bytes"?"RAM MiB":"CPU cores",descending:true};
  saveUiPreferences();renderTelemetry();
});
$("metrics-filter").addEventListener("input",renderTelemetry);
$("history-range").addEventListener("change",async()=>{
  if (state.busy) return;
  state.historyRange=$("history-range").value;
  state.metrics=null;
  renderTelemetry();
  await refresh();
});
$("refresh").addEventListener("click", refresh);
$("apply-namespace").addEventListener("click", () => useNamespace($("namespace").value.trim()));
$("namespace").addEventListener("keydown", (event) => {
  if (event.key === "Enter") void useNamespace(event.target.value.trim());
});
$("context").addEventListener("change", async () => {
  if (state.busy) return;
  state.context = $("context").value;
  state.ready=Boolean(state.context);
  state.customType=null;state.types=[];state.discoveryContext=null;state.network=null;
  $("type-search").value="";populateTypes();
  state.rows = [];
  state.overview=null;
  state.metrics=null;
  state.selected = null;
  $("namespace-options").replaceChildren();
  $("filter").value = "";
  render();
  await refresh();
});
$("load-namespaces").addEventListener("click", () => perform("Loading namespaces…", async () => {
  if (!state.ready) return;
  const data = await api({ op: "namespaces", target: target() });
  $("namespace-options").replaceChildren();
  for (const namespace of data.namespaces) {
    const option = document.createElement("option");
    option.value = namespace;
    $("namespace-options").append(option);
  }
  $("namespace").focus();
  $("status").textContent = "Namespace suggestions loaded. You can also type a namespace directly.";
}));
document.querySelectorAll("[data-kind]").forEach((button) => button.addEventListener("click", () => switchKind(button.dataset.kind)));
$("events-controls").addEventListener("submit",event=>{
  event.preventDefault();
  state.eventsFilter={event_type:$("events-type").value||null,resource:$("events-resource").value.trim()||null,
    reason:$("events-reason").value.trim()||null,since_seconds:$("events-since").value===""?null:Number($("events-since").value)};
  void refresh();
});
$("rbac-controls").addEventListener("submit",event=>{
  event.preventDefault();
  state.rbacSubject={kind:$("rbac-kind").value,name:$("rbac-name").value.trim(),namespace:$("rbac-namespace").value.trim()||null,
    groups:$("rbac-groups").value.split(",").map(s=>s.trim()).filter(Boolean)};
  void refresh();
});
$("settings-open").addEventListener("click",()=>perform("Reading view settings…",async()=>{
  const data=await api({op:"view_config",reload:false,source:null});
  $("settings-source").value=data.source;$("settings-inspector").checked=!state.inspectorHidden;
  $("settings-width").value=state.inspectorWidth;$("settings-error").textContent="";
  $("settings-dialog").showModal();
}));
$("settings-cancel").addEventListener("click",()=>$("settings-dialog").close());
async function changeViews(reload) {
  $("settings-error").textContent="";
  if (!$("settings-width").reportValidity()) return;
  await perform("Validating view configuration…",async()=>{
    try {
      const data=await api({op:"view_config",reload,source:reload?null:$("settings-source").value});
      state.viewConfig=data.views;state.preferencesSource=data.source;
      state.inspectorHidden=!$("settings-inspector").checked;state.inspectorWidth=Number($("settings-width").value);
      saveUiPreferences();render();$("settings-dialog").close();
    } catch(error) {$("settings-error").textContent=error.message;throw error;}
  });
}
$("settings-apply").addEventListener("click",()=>changeViews(false));
$("settings-reload").addEventListener("click",()=>changeViews(true));
function clearDiagnosticPreview() {
  state.diagnosticBundle=null;$("diagnostics-reviewed").checked=false;
  $("diagnostics-reviewed").disabled=true;$("diagnostics-download").disabled=true;
  $("diagnostics-preview").textContent="Choose diagnostics, then generate a redacted preview.";
}
$("diagnostics-open").addEventListener("click",()=>{
  clearDiagnosticPreview();$("diagnostics-error").textContent="";$("diagnostics-dialog").showModal();
});
$("diagnostics-cancel").addEventListener("click",()=>$("diagnostics-dialog").close());
$("diagnostics-selection").addEventListener("change",clearDiagnosticPreview);
$("diagnostics-build").addEventListener("click",()=>perform("Collecting selected diagnostics…",async()=>{
  clearDiagnosticPreview();$("diagnostics-error").textContent="";
  const selected=[...$("diagnostics-selection").querySelectorAll("input:checked")].map(input=>input.value);
  try {
    const data=await api({op:"diagnostics",target:target(),selected,kind:kinds.includes(state.kind)||state.kind==="argo"?state.kind:"nodes",
      subject:state.rbacSubject.name?state.rbacSubject:null});
    const current=[...$("diagnostics-selection").querySelectorAll("input:checked")].map(input=>input.value);
    if (JSON.stringify(current)!==JSON.stringify(selected)) throw new Error("Selection changed; generate a new preview.");
    state.diagnosticBundle=data.bundle;$("diagnostics-preview").textContent=JSON.stringify(data.bundle,null,2);
    $("diagnostics-reviewed").disabled=false;
  } catch(error) {$("diagnostics-error").textContent=error.message;throw error;}
}));
$("diagnostics-reviewed").addEventListener("change",()=>{
  $("diagnostics-download").disabled=!state.diagnosticBundle || !$("diagnostics-reviewed").checked;
});
$("diagnostics-download").addEventListener("click",()=>{
  if (!state.diagnosticBundle || !$("diagnostics-reviewed").checked) return;
  const url=URL.createObjectURL(new Blob([JSON.stringify(state.diagnosticBundle,null,2)],{type:"application/json"}));
  const link=element("a");link.href=url;link.download="kube-commander-diagnostics.json";
  document.body.append(link);link.click();link.remove();setTimeout(()=>URL.revokeObjectURL(url),0);
});
function renderUtility() {
  const preset=state.utilityPresets.find(p=>p.name===$("utility-preset").value);
  $("utility-description").textContent=preset?`${preset.image} — ${preset.description}`:"Preset unavailable; refresh the connection.";
  const identity=`${$("utility-namespace").value.trim()}/${$("utility-name").value.trim()}`;
  $("utility-target").textContent=`Context ${state.context} · new pod ${identity}`;
  $("utility-create").disabled=!sensitiveEnabled() || !preset || $("utility-confirm").value!==identity;
}
$("utility-open").addEventListener("click",()=>{
  $("utility-namespace").value=state.namespace||"default";$("utility-confirm").value="";
  $("utility-error").textContent=!sensitiveEnabled()?"Utility creation requires --allow-sensitive and is unavailable in demo.":"";
  renderUtility();$("utility-dialog").showModal();
});
["utility-preset","utility-namespace","utility-name","utility-confirm"].forEach(id=>$(id).addEventListener("input",renderUtility));
$("utility-cancel").addEventListener("click",()=>$("utility-dialog").close());
$("utility-create").addEventListener("click",()=>perform("Creating utility pod…",async()=>{
  try {
    if (!sensitiveEnabled()) throw new Error("Sensitive operations disabled");
    const namespace=$("utility-namespace").value.trim(),name=$("utility-name").value.trim();
    await api({op:"utility_pod",target:{context:state.context,namespace},name,preset:$("utility-preset").value},
      $("utility-confirm").value);
    $("utility-dialog").close();notice(`Created ${namespace}/${name}. Select this pod and choose Exec terminal to attach; delete explicitly after use.`);
    await fetchRows();
  } catch(error) {$("utility-error").textContent=error.message;throw error;}
}));
$("full-details").addEventListener("click", inspect);
$("close-text").addEventListener("click", () => $("text-dialog").close());
$("cancel-action").addEventListener("click", () => $("confirm-dialog").close());
$("confirm-dialog").addEventListener("close", () => { state.pending = null; });
$("confirm-input").addEventListener("input", () => {
  $("confirm-action").disabled = !state.pending || (!state.pending.uiOnly && !sensitiveEnabled()) ||
    $("confirm-input").value !== (state.pending.expected??identity(state.pending.row));
});
$("confirm-input").addEventListener("keydown", (event) => { if (event.key === "Enter") void mutate(); });
$("confirm-action").addEventListener("click", mutate);
$("help").addEventListener("click", () => showText("Keyboard shortcuts", [
  "1 / 6             Overview / Metrics",
  "Shift+E / Shift+B Events / RBAC explorer",
  "2 / 3 / 4 / 5    Nodes / Pods / Deployments / Namespaces",
  "↑ ↓ / j k        Select resource", "/                 Filter resources",
  "c / n             Focus context / namespace", "r                 Refresh",
  "Enter             Inspect / use namespace", "l                 Live pod logs",
  "x / u / d         Cordon / uncordon / drain node", "Shift+R           Restart deployment",
  "Esc               Close dialog / clear filter", "?                 Shortcuts",
  "", "All mutations require typing the full resource identity.",
  "Drain respects PDBs and local-storage safeguards.",
  "The application never changes kubeconfig's current-context.",
].join("\n")));
document.addEventListener("keydown", (event) => {
  if (document.querySelector("dialog[open]") || event.ctrlKey || event.metaKey || event.altKey) return;
  if (document.activeElement === themeButton && ["Enter", " "].includes(event.key)) return;
  if (["INPUT", "SELECT", "TEXTAREA"].includes(document.activeElement.tagName)) {
    if (event.key === "Escape" && document.activeElement === $("filter")) {
      $("filter").value = ""; $("filter").blur(); render();
    }
    return;
  }
  if (event.key==="1") void switchKind("overview");
  else if (event.key==="E") void switchKind("events");
  else if (event.key==="B") void switchKind("rbac");
  else if (event.key==="6") void switchKind("metrics");
  else if (event.key==="7") void switchKind("resourcequotas");
  else if (event.key==="8") void switchKind("argo");
  else if (kinds[Number(event.key) - 2]) void switchKind(kinds[Number(event.key) - 2]);
  else if (event.key === "/") { event.preventDefault(); $("filter").focus(); }
  else if (event.key === "r") void refresh();
  else if (event.key === "c") $("context").focus();
  else if (event.key === "n") $("namespace").focus();
  else if (event.key === "l") openLiveLogs();
  else if (event.key === "e") editQuota();
  else if (event.key === "d") confirmAction("drain");
  else if (event.key === "x") confirmAction("cordon");
  else if (event.key === "u") confirmAction("uncordon");
  else if (event.key === "R") confirmAction("restart");
  else if (event.key === "?") $("help").click();
  else if (event.key === "Enter") inspect();
  else if (["ArrowDown", "ArrowUp", "j", "k"].includes(event.key)) {
    event.preventDefault();
    const rows = visible();
    const current = rows.findIndex((r) => r.uid === state.selected);
    const offset = ["ArrowDown", "j"].includes(event.key) ? 1 : -1;
    state.selected = rows[Math.max(0, Math.min(rows.length - 1, current + offset))]?.uid ?? null;
    render();
    document.querySelector(".resource-row.selected")?.scrollIntoView({ block: "nearest" });
  }
});
window.addEventListener("beforeunload", (event) => {
  if (state.mutating || state.sessions.size || state.split) { event.preventDefault(); event.returnValue = ""; }
});
setInterval(() => {
  if (!state.split && state.ready && !state.busy && !state.failed && !document.hidden &&
      !document.querySelector("dialog[open]") && Date.now() - state.refreshed >= state.refreshSeconds * 1000) {
    void refresh();
  }
}, 1000);
function sensitiveEnabled() {return state.allowSensitive && !state.demo;}
const localApi=(request,confirmation=null)=>api(request,confirmation,"/api/local");
async function loadLocalBootstrap() {
  const data=await localApi({op:"bootstrap"});
  if (data.type!=="local_bootstrap") throw new Error("Unexpected local capability response");
  state.allowSensitive=data.allow_sensitive===true;state.demo=data.demo===true;
  state.reposRoot=data.repos_root||"";state.localReady=true;render();
}
const typeLabel=(ty)=>`${ty.kind} · ${ty.group?`${ty.plural}.${ty.group}`:ty.plural} · ${ty.version}${ty.namespaced?"":" · cluster-scoped"}`;
const typeKey=(ty)=>`${ty.group}/${ty.version}/${ty.plural}`;
// Types behind the Overview's controller and storage cards, in card order. The
// explorer always offers them, so a card opens even when discovery fails.
const dashboardTypes=[
  {group:"apps",version:"v1",plural:"statefulsets",kind:"StatefulSet",namespaced:true},
  {group:"apps",version:"v1",plural:"daemonsets",kind:"DaemonSet",namespaced:true},
  {group:"apps",version:"v1",plural:"replicasets",kind:"ReplicaSet",namespaced:true},
  {group:"batch",version:"v1",plural:"jobs",kind:"Job",namespaced:true},
  {group:"",version:"v1",plural:"persistentvolumeclaims",kind:"PersistentVolumeClaim",namespaced:true},
  {group:"",version:"v1",plural:"persistentvolumes",kind:"PersistentVolume",namespaced:false},
];
function openType(ty) {
  if (state.busy) return;
  state.customType=ty;
  $("type-search").value="";$("resource-type").value="";populateTypes();
  void switchKind("explorer");
}

function populateTypes() {
  const previous=$("resource-type").value || (state.customType?typeKey(state.customType):"");
  const query=$("type-search").value.toLowerCase();
  $("resource-type").replaceChildren(element("option","","Choose a discovered API type…"));
  $("resource-type").firstChild.value="";
  for (const ty of state.types.filter(ty=>typeLabel(ty).toLowerCase().includes(query))) {
    const option=element("option","",typeLabel(ty));option.value=typeKey(ty);$("resource-type").append(option);
  }
  $("resource-type").value=previous;
  $("type-open").disabled=state.busy || !$("resource-type").value;
}
async function discoverTypes() {
  const data=await api({op:"discover_types",target:target()});
  if (data.type!=="types") throw new Error("Unexpected API discovery response");
  state.types=[...data.types,...dashboardTypes.filter(ty=>!data.types.some(found=>typeKey(found)===typeKey(ty)))];
  // Retry discovery on the next refresh if it failed.
  state.discoveryContext=data.error?null:data.context||state.context;
  if (state.customType) state.customType=state.types.find(ty=>typeKey(ty)===typeKey(state.customType))||null;
  populateTypes();
  $("type-evidence").textContent=`${data.types.length} discovered types · ${data.context||state.context}${data.error?` · PARTIAL / unavailable: ${data.error}`:""}`;
  if (data.error) notice(data.error,true);
}
$("type-search").addEventListener("input",populateTypes);
$("resource-type").addEventListener("change",populateTypes);
$("type-discover").addEventListener("click",()=>perform("Discovering Kubernetes APIs…",discoverTypes));
$("explorer-controls").addEventListener("submit",event=>{
  event.preventDefault();
  const ty=state.types.find(ty=>typeKey(ty)===$("resource-type").value);
  if (!ty || state.busy) return;
  state.customType=ty;state.rows=[];state.selected=null;render();void refresh();
});
$("network-type").addEventListener("change",render);
function renderNetworkEvidence() {
  const data=state.network;
  $("network-sources").textContent=data?`${data.partial?"PARTIAL INVENTORY\n":""}${typeof data.sources==="string"?data.sources:JSON.stringify(data.sources,null,2)}`:"Discovery pending.";
}
$("network-evidence").addEventListener("click",()=>{
  if (!state.network) return;
  showText("Network inventory · configured route evidence",typeof state.network.inventory==="string"?
    state.network.inventory:JSON.stringify(state.network.inventory,null,2));
});

function actionButton(label,handler,sensitive=false) {
  const button=element("button","",label);
  if (sensitive) button.dataset.sensitive="";
  button.disabled=state.busy || (sensitive && !sensitiveEnabled());
  if (sensitive && !sensitiveEnabled()) button.title="Requires explicit server --allow-sensitive; unavailable in demo.";
  button.addEventListener("click",handler);$("actions").append(button);
}
function reportOperation(op,row=null) {
  const request={op,target:target()};
  if (row) request.resource=structuredClone(row);
  return perform("Loading report…",async()=>{
    const data=await api(request);
    if (!["report","relations"].includes(data.type)) throw new Error("Unexpected report response");
    showText(data.title||`${op} · ${row?identity(row):state.context}`,data.text||"(No report output)");
  });
}
function renderParityActions(row) {
  if (state.kind==="repos") {
    actionButton(row.raw.directory?"Open directory":"Read file",openRepoSelection);
    if (editableRepoFile(row)) actionButton("Edit in $EDITOR / Vim…",()=>openSessionDialog("editor",row),true);
    return;
  }
  if (!row.raw?.apiVersion || !row.raw?.kind) return;
  const kind=row.raw.kind;
  actionButton("Relationships / route dependencies",()=>reportOperation("relations",row));
  actionButton("Current permissions",()=>reportOperation("permissions"));
  if (kind==="Job") actionButton("Job logs",()=>reportOperation("job_logs",row));
  if (kind==="Deployment") {
    actionButton("Scale…",()=>openOperation("Scale workload",
      `Context ${state.context} · ${identity(row)}\nSet desired replicas. Controllers and GitOps may override this value.`,
      [{label:"Desired replicas",type:"number",min:0,max:2147483647,value:row.raw.spec?.replicas??1}],
      values=>reviewChange(row,{action:"scale",replicas:Number(values[0])})),true);
  }
  if (kind==="CronJob") {
    actionButton("Suspend",()=>reviewChange(row,{action:"suspend",suspend:true}),true);
    actionButton("Resume",()=>reviewChange(row,{action:"suspend",suspend:false}),true);
  }
  if (kind==="CronJob") actionButton("Trigger job…",()=>openOperation("Trigger CronJob",
    `Create a Job from ${identity(row)} in context ${state.context}.`,
    [{label:"New Job name",value:`${row.name.slice(0,40)}-manual-${Math.floor(Date.now()/1000)}`,maxLength:63,pattern:"[a-z0-9]([a-z0-9-]*[a-z0-9])?"}],
    values=>reviewChange(row,{action:"trigger",job_name:values[0]})),true);
  if (["Pod","Job","Namespace"].includes(kind)) actionButton(`Delete ${kind}…`,()=>{
    reviewChange(row,{action:"delete",kind:kind.toLowerCase()});
  },true);
  if (kind==="Node") actionButton("SSH / remote command…",()=>openSessionDialog("ssh",row),true);
  if (kind==="Pod") actionButton("Exec terminal…",()=>openSessionDialog("exec",row),true);
  if (["Pod","Service"].includes(kind)) actionButton("Port-forward…",()=>openSessionDialog("forward",row),true);
}
async function reviewChange(row,change) {
  if (!sensitiveEnabled() || state.busy) return;
  const request={op:"change",target:target(),resource:structuredClone(row),change};
  await perform("Preparing server-side change review…",async()=>{
    const data=await api(request,null,"/api/command",true);
    if (data.type!=="report") throw new Error("The server did not return a change review. No mutation attempted.");
    reviewOperation({
      row:structuredClone(row),expected:identity(row),target:request.target,request,
    },`${change.action} · ${row.raw.kind}`,
    `${data.text}\n\n${change.action==="delete"?"Deletion cannot be undone. Namespace deletion removes all contained resources. Controllers may recreate Pods / Jobs.":"Command acceptance is not rollout or workload completion."}\nThe server checks current UID / resource version before writing.`,
    identity(row),request.target.context);
  });
}
function reviewOperation(pending,title,description,resource,context) {
  state.pending=pending;
  $("confirm-title").textContent=title;$("confirm-explanation").textContent=description;
  $("confirm-context").textContent=context;$("confirm-resource").textContent=resource;
  $("confirm-expected").textContent=pending.expected;$("confirm-input").value="";
  $("confirm-action").disabled=true;$("confirm-dialog").showModal();$("confirm-input").focus();
}
let operationHandler=null;
function openOperation(title,description,fields,handler) {
  if (!sensitiveEnabled() || state.busy) return;
  operationHandler=handler;$("operation-title").textContent=title;
  $("operation-description").textContent=description;$("operation-error").textContent="";
  $("operation-fields").replaceChildren();
  for (const field of fields) {
    const label=element("label","",field.label);
    const input=element("input");input.type=field.type||"text";input.value=String(field.value??"");
    input.required=!field.optional;input.maxLength=field.maxLength||4096;
    for (const key of ["min","max","pattern"]) if (field[key]!==undefined) input[key]=String(field[key]);
    if (input.type==="number") input.step="1";
    label.append(input);$("operation-fields").append(label);
  }
  $("operation-dialog").showModal();$("operation-fields").querySelector("input")?.focus();
}
$("operation-cancel").addEventListener("click",()=>$("operation-dialog").close());
$("operation-form").addEventListener("submit",event=>{
  event.preventDefault();if (!sensitiveEnabled() || !operationHandler) return;
  const values=[...$("operation-fields").querySelectorAll("input")].map(input=>input.value);
  if (values.some(value=>/[\x00-\x1f\x7f]/.test(value))) {
    $("operation-error").textContent="Use plain text without control characters.";return;
  }
  const handler=operationHandler;$("operation-dialog").close();handler(values);
});

function repoRequest(operation) {return {op:"repos",repo:state.repo,directory:state.directory,operation};}
function editableRepoFile(row) {
  return state.repo!==null && row?.status==="File" && !row.raw?.directory && !row.raw?.parent &&
    typeof row.raw?.relative==="string" && row.raw.relative.length>0;
}
async function browseRepos() {
  const data=await localApi(repoRequest({action:"browse"}));
  if (data.type!=="repos") throw new Error("Unexpected repository browser response");
  state.rows=data.rows;state.repo=data.repo;state.directory=data.directory||"";
  renderRepoControls();
  if (data.text) $("repo-location").textContent+=`\n${data.text}`;
}
function renderRepoControls() {
  $("repo-location").textContent=`Configured root: ${state.reposRoot||"(server-configured; bootstrap unavailable)"} · Repository: ${state.repo??"(choose below)"} · Directory: ${state.directory||"."}`;
  for (const id of ["repo-diff","repo-apply"]) $(id).disabled=state.busy || state.repo===null ||
    (id==="repo-apply" && !sensitiveEnabled());
  $("repo-up").disabled=state.busy || state.repo===null;
  $("repo-open").disabled=state.busy || !selected();
  $("repo-edit").disabled=state.busy || !sensitiveEnabled() || !editableRepoFile(selected()) || state.sessions.size>=8;
  $("repo-edit").title=!sensitiveEnabled()?"Requires --allow-sensitive; disabled in demo.":
    state.sessions.size>=8?"Close a terminal session before opening another editor.":"Select a regular file inside an opened repository. Saving in the editor changes the file.";
}
async function repoNavigate(repo,directory) {
  await perform("Browsing repositories…",async()=>{
    const data=await localApi({op:"repos",repo,directory,operation:{action:"browse"}});
    if (data.type!=="repos") throw new Error("Unexpected repository response");
    state.repo=data.repo;state.directory=data.directory||"";state.rows=data.rows;state.selected=null;render();
  });
}
function repoUp() {
  if (state.directory) return repoNavigate(state.repo,state.directory.split("/").filter(Boolean).slice(0,-1).join("/"));
  return repoNavigate(null,"");
}
async function openRepoSelection() {
  const row=selected();if (!row || state.busy) return;
  if (row.raw.parent) return repoUp();
  const path=row.raw.relative;
  if (typeof path!=="string") {notice("Selected entry has no relative path.",true);return;}
  if (state.repo===null) return repoNavigate(path,"");
  if (row.raw.directory) return repoNavigate(state.repo,path);
  const request=repoRequest({action:"read",path});
  await perform("Reading repository file…",async()=>{
    const data=await localApi(request);
    if (data.type!=="report") throw new Error("Unexpected file response");
    showText(data.title||path,data.text);
  });
}
$("repo-root").addEventListener("click",()=>repoNavigate(null,""));
$("repo-up").addEventListener("click",repoUp);
$("repo-open").addEventListener("click",openRepoSelection);
$("repo-edit").addEventListener("click",()=>{
  const row=selected();if (editableRepoFile(row)) openSessionDialog("editor",row);
});
$("repo-diff").addEventListener("click",()=>perform("Reading Git diff…",async()=>{
  const data=await localApi(repoRequest({action:"diff"}));
  if (data.type!=="report") throw new Error("Unexpected diff response");
  showText(data.title||"Git diff",data.text||"(No changes)");
}));
$("repo-apply").addEventListener("click",()=>{
  if (state.repo===null || !sensitiveEnabled()) return;
  const kind=$("repo-operation").value;
  const fields={
    new_file:[{label:"Relative path (creates an empty file; never overwrites)",value:state.directory?`${state.directory}/`:""}],
    stage:[{label:"Relative file path",value:selected()?.raw?.directory?"":selected()?.raw?.relative||""}],
    branch:[{label:"New branch name"}],commit:[{label:"Commit message (staged files only)"}],
    push:[{label:"Remote name"}],
    pull_request:[{label:"Base branch"},{label:"PR title"},{label:"PR body (plain text)",optional:true},
      {label:"Draft: yes / no",value:"no",pattern:"yes|no"}],
  }[kind];
  const request=repoRequest({action:"apply",kind,values:[]});
  openOperation(`Git · ${kind}`,`Repository ${state.repo}\nOnly the configured repository root is accessible. Git may run repository hooks, use credentials and publish changes. Review diff before committing or pushing.`,fields,values=>{
    request.operation.values=values;
    reviewOperation({expected:"RUN",execute:async confirmation=>{
      const data=await localApi(request,confirmation);
      if (data.type!=="mutated") throw new Error("Unexpected Git response; inspect repository before retrying.");
      showText("Git operation completed",data.text);
      await browseRepos();render();
    }},`Git · ${kind}`,`${JSON.stringify(request.operation,null,2)}\nThis is a real local / remote Git operation.`,request.repo,"Local repositories");
  });
});

const bookmarksKey="kube-commander-personal-bookmarks";
let personalBookmarks=[];
function safeLink(value) {
  try {const url=new URL(value);return ["http:","https:"].includes(url.protocol) && !url.username && !url.password?url.href:null;}
  catch {return null;}
}
try {
  const saved=JSON.parse(localStorage.getItem(bookmarksKey)||"[]");
  if (!Array.isArray(saved) || saved.length>100 || saved.some(entry=>!entry || typeof entry.name!=="string" ||
    entry.name.length>256 || typeof entry.url!=="string" || entry.url.length>4096 || !safeLink(entry.url) ||
    !["personal","context"].includes(entry.scope) || (entry.scope==="context" && typeof entry.context!=="string"))) throw new Error("Invalid personal links");
  personalBookmarks=saved;
} catch(error) {console.warn("Personal bookmarks could not be loaded.",error);}
let configuredLinks=[];
function renderBookmarks() {
  $("bookmark-entries").replaceChildren();
  const entries=[...configuredLinks.map(entry=>({...entry,configured:true})),
    ...personalBookmarks.map((entry,index)=>({...entry,index})).filter(entry=>entry.scope!=="context" || entry.context===state.context)];
  for (const entry of entries) {
    const url=safeLink(entry.url);const row=element("div","bookmark-entry");
    if (url) {
      const link=element("a","button secondary",`${entry.name} ↗`);link.href=url;
      link.target="_blank";link.rel="noopener noreferrer";row.append(link);
    } else row.append(element("span","metric-error",`${entry.name}: unsupported or invalid URL`));
    row.append(element("span","muted",`${entry.configured?entry.scope:`personal / ${entry.scope}`}${entry.context?` · ${entry.context}`:""}`));
    if (!entry.configured) {
      const remove=element("button","button secondary","Remove");
      remove.addEventListener("click",()=>{
        const next=personalBookmarks.filter((_,index)=>index!==entry.index);
        try {localStorage.setItem(bookmarksKey,JSON.stringify(next));personalBookmarks=next;renderBookmarks();}
        catch {notice("Bookmark could not be removed from browser storage.",true);}
      });row.append(remove);
    }
    $("bookmark-entries").append(row);
  }
  if (!entries.length) $("bookmark-entries").append(element("p","muted","No links configured for this scope."));
}
async function loadBookmarks() {
  configuredLinks=[];renderBookmarks();
  const data=await localApi({op:"links",target:state.context?target():null});
  if (data.type!=="links") throw new Error("Unexpected bookmarks response");
  configuredLinks=data.entries;renderBookmarks();
}
$("bookmark-form").addEventListener("submit",event=>{
  event.preventDefault();
  const url=safeLink($("bookmark-url").value);
  const name=$("bookmark-name").value.trim(),scope=$("bookmark-scope").value;
  if (!url || !name || personalBookmarks.length>=100 || (scope==="context" && !state.context)) {
    notice("Use a name and HTTP(S) URL without credentials. Maximum 100 personal links; context links need a selected context.",true);return;
  }
  const next=[...personalBookmarks,{name,url,scope,context:scope==="context"?state.context:null}];
  try {localStorage.setItem(bookmarksKey,JSON.stringify(next));personalBookmarks=next;renderBookmarks();$("bookmark-form").reset();}
  catch {notice("Personal link could not be saved in browser storage.",true);}
});

function sessionLive(session) {
  return session.exit_code==null && !["exited","closed","failed","expired","terminated"].includes(String(session.state).toLowerCase());
}
function activeSession() {return state.sessions.get(state.activeSession);}
function renderSessionControls() {
  const session=activeSession();
  const disabled=state.busy || !sensitiveEnabled() || !session || !sessionLive(session) || session.pollPaused;
  for (const id of ["session-send-button","session-interrupt","session-resize"]) $(id).disabled=disabled;
  $("session-close").disabled=state.busy || !session || !sensitiveEnabled();
  $("session-unmonitor").disabled=state.busy || !session;
  $("session-scroll-up").disabled=state.busy || !session || session.pollPaused || (session.scrollback||0)>=500;
  $("session-live").disabled=state.busy || !session || session.pollPaused || !session.scrollback;
  $("session-input").disabled=disabled;
  $("session-new").disabled=state.busy || !sensitiveEnabled() || !state.context || state.sessions.size>=8;
  $("session-new").title=!state.context?"Select a cluster context before starting a managed session.":"";
  $("session-screen").setAttribute("aria-readonly",String(disabled));
}
function renderSessions() {
  $("session-tabs").replaceChildren();
  for (const session of state.sessions.values()) {
    const button=element("button",`button ${session.id===state.activeSession?"active":"secondary"}`,`${session.title||session.id} · ${session.state}`);
    button.setAttribute("role","tab");button.setAttribute("aria-selected",String(session.id===state.activeSession));
    button.setAttribute("aria-controls","session-console");
    button.addEventListener("click",()=>{state.activeSession=session.id;renderSessions();});
    $("session-tabs").append(button);
  }
  const session=activeSession();$("session-console").hidden=!session;
  if (session) {
    $("session-title").textContent=session.title||session.id;
    const cursor=Array.isArray(session.cursor)?` · cursor ${session.cursor[0]},${session.cursor[1]}${session.cursor_hidden?" (hidden)":""}`:"";
    $("session-state").textContent=`${session.id} · ${session.state}${session.exit_code!=null?` · exit ${session.exit_code}`:""}${cursor}${session.scrollback?` · history: ${session.scrollback} lines above live`:" · live"}${session.pollPaused?" · polling paused; explicitly resume below":""}${session.origin?` · ${session.origin}`:""}`;
    const signature=JSON.stringify([session.cells||session.lines,session.cursor,session.cursor_hidden,session.scrollback]);
    if ($("session-screen").dataset.snapshot!==signature || $("session-screen").dataset.session!==session.id) {
      renderTerminalScreen(session);$("session-screen").dataset.snapshot=signature;
      if ($("session-screen").dataset.session!==session.id) {
        $("session-cols").value=session.cols||100;$("session-rows").value=session.rows||30;
      }
      $("session-screen").dataset.session=session.id;
    }
    $("session-error").textContent=session.clientError||session.error||"";
  }
  renderSessionControls();
}
function renderTerminalScreen(session) {
  const screen=$("session-screen");
  if (!Array.isArray(session.cells)) {screen.textContent=(session.lines||[]).join("\n");return;}
  screen.replaceChildren();
  const color=value=>typeof value==="string" && /^#(?:[0-9a-f]{3}|[0-9a-f]{6}|[0-9a-f]{8})$/i.test(value)?value:null;
  session.cells.forEach((runs,rowIndex)=>{
    const row=element("span","terminal-row");
    for (const run of Array.isArray(runs)?runs:[]) {
      if (typeof run.text!=="string") continue;
      const span=element("span","",run.text);
      let fg=color(run.fg)||"var(--text)",bg=color(run.bg)||"var(--bg)";
      if (run.inverse===true) [fg,bg]=[bg,fg];
      span.style.color=fg;span.style.backgroundColor=bg;
      if (run.bold===true) span.style.fontWeight="bold";
      if (run.italic===true) span.style.fontStyle="italic";
      if (run.underline===true) span.style.textDecoration="underline";
      row.append(span);
    }
    row.append(document.createTextNode("\n"));screen.append(row);
  });
  if (!session.cursor_hidden && !session.scrollback && Array.isArray(session.cursor) && session.cursor.length===2 &&
      session.cursor.every(value=>Number.isInteger(value) && value>=0)) {
    const cursor=element("span","terminal-cursor");cursor.setAttribute("aria-hidden","true");
    cursor.style.left=`calc(12px + ${session.cursor[1]}ch)`;
    cursor.style.top=`calc(12px + ${session.cursor[0]} * 1.3em)`;screen.append(cursor);
  }
}
function acceptSession(data,extra={}) {
  if (data.type!=="session" || typeof data.id!=="string" || !Array.isArray(data.lines) ||
    data.lines.some(line=>typeof line!=="string")) throw new Error("Unexpected terminal response; no session will be started again automatically.");
  const previous=state.sessions.get(data.id)||{sending:Promise.resolve(),queued:0,polling:false,pollPaused:false};
  state.sessions.set(data.id,{...previous,...data,...extra});
  if (!state.activeSession) state.activeSession=data.id;
  renderSessions();
}
function openSessionDialog(mode="local",row=null) {
  if (!sensitiveEnabled() || state.busy || state.sessions.size>=8) return;
  const resource=row||selected();
  state.sessionStarting={target:target(),resource:resource?structuredClone(resource):null,
    editor:state.kind==="repos" && editableRepoFile(resource)?{repo:state.repo,path:resource.raw.relative}:null};
  $("session-mode").value=mode;$("ssh-command").value="";$("ssh-address").value="";
  const snapshot=state.sessionStarting;
  $("editor-target").textContent=snapshot.editor?
    `Captured repository: ${snapshot.editor.repo} · File: ${snapshot.editor.path}\nRuns $EDITOR / Vim locally; no cluster context is required. Saving writes to this file. Review Git diff after editing.`:
    "Choose a regular file in Repositories, then use Edit selected file.";
  $("session-target").textContent=mode==="editor" && snapshot.editor?
    `Local repository: ${snapshot.editor.repo} · File: ${snapshot.editor.path}\nStarting uses this captured file, not subsequent navigation.`:
    `Context: ${snapshot.target.context} · Namespace: ${snapshot.target.namespace||"(all; utility uses default)"} · Selected: ${snapshot.resource?`${snapshot.resource.raw?.kind||"file"} ${identity(snapshot.resource)}`:"none"}\nStarting uses this captured selection, not subsequent navigation.`;
  $("exec-container").replaceChildren();
  for (const container of snapshot.resource?.raw?.spec?.containers||[]) {
    const option=element("option","",container.name);option.value=container.name;$("exec-container").append(option);
  }
  const ports=snapshot.resource?.raw?.spec?.ports||snapshot.resource?.raw?.spec?.containers?.flatMap(c=>c.ports||[])||[];
  $("forward-remote").value=ports[0]?.port||ports[0]?.containerPort||80;
  $("session-start-error").textContent="";renderSessionFields();$("session-dialog").showModal();
}
function renderSessionFields() {
  const mode=$("session-mode").value;
  for (const label of document.querySelectorAll("[data-session-field]")) {
    const enabled=label.dataset.sessionField.split(" ").includes(mode);
    label.hidden=!enabled;
    for (const input of label.querySelectorAll("input,select")) input.disabled=!enabled;
  }
}
$("session-mode").addEventListener("change",renderSessionFields);
$("session-new").addEventListener("click",()=>openSessionDialog());
$("session-cancel").addEventListener("click",()=>$("session-dialog").close());
$("session-form").addEventListener("submit",event=>{
  event.preventDefault();if (!sensitiveEnabled() || !state.sessionStarting) return;
  try {
    const captured=state.sessionStarting,resource=captured.resource,mode=$("session-mode").value;
    if (mode!=="editor" && !captured.target.context) throw new Error("This managed session requires a selected context. Repository editors do not.");
    let session={mode};
    if (mode==="editor") {
      if (!captured.editor) throw new Error("Select a regular file inside an opened repository, then choose Edit selected file.");
      session={mode,repo:captured.editor.repo,path:captured.editor.path};
    } else if (mode==="ssh") {
      if (resource?.raw?.kind!=="Node") throw new Error("Select a Node and choose its SSH action first.");
      session={mode,resource,command:$("ssh-command").value||null};
    } else if (mode==="ssh_address") {
      const address=$("ssh-address").value.trim();
      if (!address || /[\s\x00-\x1f\x7f]/.test(address)) throw new Error("Enter a plain SSH address, without whitespace.");
      if ($("ssh-command").value) throw new Error("Manual-address SSH is interactive only. Use selected-node SSH for remote commands.");
      session={mode,address,command:null};
    } else if (mode==="exec") {
      if (resource?.raw?.kind!=="Pod" || !$("exec-container").value) throw new Error("Select a Pod with a container and choose its Exec terminal action.");
      session={mode,resource,container:$("exec-container").value,shell:$("exec-shell").value};
    } else if (mode==="forward") {
      if (!["Pod","Service"].includes(resource?.raw?.kind)) throw new Error("Select a Pod or Service and choose its Port-forward action.");
      const local=Number($("forward-local").value),remote=Number($("forward-remote").value);
      if (![local,remote].every(port=>Number.isInteger(port) && port>=1 && port<=65535)) throw new Error("Ports must be integers from 1 to 65535.");
      session={mode,resource,resource_type:resource.raw.kind.toLowerCase(),local,remote};
    } else if (mode==="utility") {
      const name=$("session-utility-name").value.trim();
      if (!/^[a-z0-9]([a-z0-9-]*[a-z0-9])?$/.test(name) || name.length>63) throw new Error("Use a valid utility pod name (at most 63 characters).");
      session={mode,name,preset:$("session-utility-preset").value};
    }
    if (session.command && /[\x00\r\n]/.test(session.command)) throw new Error("Use a single-line remote command without NUL characters.");
    const sessionTarget={...captured.target};
    if (mode==="utility" && !sessionTarget.namespace) sessionTarget.namespace="default";
    const request={op:"session_start",target:sessionTarget,session,cols:100,rows:30};
    $("session-dialog").close();
    reviewOperation({expected:"RUN",execute:async confirmation=>{
      const data=await localApi(request,confirmation);
      acceptSession(data,{origin:mode==="editor"?`editor · ${session.repo}/${session.path}`:
        `${mode} · ${sessionTarget.context} / ${sessionTarget.namespace||"*"}${resource?` · ${identity(resource)}`:""}`});
      state.activeSession=data.id;
      state.kind="sessions";state.rows=[];state.selected=null;render();
      notice(mode==="editor"?"Editor started. Saving writes to the selected file; review Git diff afterward. No automatic staging or commit. Close explicitly when finished.":
        "Terminal started. Input is sent to the real process. Close explicitly when finished; utility pods require explicit deletion.");
    }},`Start ${mode} session`,`${mode==="editor"?"Runs your configured $EDITOR (Vim fallback) in a local managed PTY. Saving changes the selected file. Editor configuration / plugins may execute commands with your user permissions. No automatic staging or commit.":mode==="local"?"Runs a local shell with your user permissions.":mode==="ssh" || mode==="ssh_address"?"SSH uses your configured identity; remote commands run with your remote account permissions.":mode==="utility"?"Creates a utility pod and attaches; the Pod remains until explicitly deleted.":"Runs a real Kubernetes exec / port-forward subprocess."}\n${JSON.stringify(session,null,2)}\nNo session is spawned until you confirm. Closing this page disconnects its lease; the server cleans it up after about 45 seconds.`,mode==="editor"?`${session.repo}/${session.path}`:resource?identity(resource):session.address||session.name||"Local shell",mode==="editor"?"Local repository (no cluster needed)":sessionTarget.context);
  } catch(error) {$("session-start-error").textContent=error.message;}
});
$("session-list").addEventListener("click",()=>perform("Listing server sessions…",async()=>{
  const data=await localApi({op:"session_list"});
  if (data.type!=="sessions") throw new Error("Unexpected session list response");
  $("server-sessions").replaceChildren();
  for (const session of data.sessions) {
    const row=element("div","bookmark-entry");
    row.append(element("span","",`${session.title||session.id} · ${session.state}`));
    const button=element("button","button secondary",state.sessions.has(session.id)?"Resume monitoring":"Monitor existing session");
    button.addEventListener("click",()=>perform("Polling selected existing session…",async()=>{
      const response=await localApi({op:"session_poll",id:session.id});
      acceptSession(response,{pollPaused:false,clientError:""});state.activeSession=session.id;renderSessions();
    }));
    row.append(button);$("server-sessions").append(row);
  }
  if (!data.sessions.length) $("server-sessions").append(element("p","muted","No server sessions."));
}));
async function pollSession(id) {
  const session=state.sessions.get(id);
  if (!session || session.polling || session.pollPaused || !sessionLive(session)) return;
  session.polling=true;
  try {
    const data=await localApi({op:"session_poll",id});
    if (state.sessions.has(id)) acceptSession(data,{polling:false});
  } catch(error) {
    const current=state.sessions.get(id);
    if (current) {current.pollPaused=true;current.polling=false;current.clientError=`Polling stopped: ${error.message}. Use List server sessions → Resume monitoring; never start again automatically.`;renderSessions();}
  } finally {const current=state.sessions.get(id);if(current)current.polling=false;}
}
setInterval(()=>{
  if (!state.split) for (const id of state.sessions.keys()) void pollSession(id);
},500);
function sendTerminal(text) {
  const session=activeSession();
  if (!session || !sessionLive(session) || session.pollPaused || !sensitiveEnabled() || state.busy || !text) return;
  if (text.length>65536 || session.queued+text.length>65536) {
  session.clientError="Input limit: 64K characters including queued input. Split your paste and wait for it to finish.";renderSessions();return;
  }
  session.queued+=text.length;
  const id=session.id;
  session.sending=session.sending.then(async()=>{
    try {
      for (const chunk of terminalChunks(text)) {
        const current=state.sessions.get(id);
        if (!current || current.pollPaused || !sessionLive(current)) throw new Error("Session stopped or polling paused; remaining input was not sent.");
        const data=await localApi({op:"session_input",id,text:chunk});
        if (state.sessions.has(id)) acceptSession(data,{clientError:""});
      }
    } catch(error) {
      const current=state.sessions.get(id);
      if (current) {current.clientError=`Input failed: ${error.message}. Input is not retried (it may already have reached the process).`;current.pollPaused=true;renderSessions();}
    } finally {
      const current=state.sessions.get(id);if(current)current.queued=Math.max(0,current.queued-text.length);
    }
  });
}
function terminalChunks(text) {
  const chunks=[];let chunk="";
  for (const character of text) {
    if (chunk.length+character.length>4096) {chunks.push(chunk);chunk="";}
    chunk+=character;
  }
  if (chunk) chunks.push(chunk);
  return chunks;
}
function terminalKey(event) {
  if (event.metaKey || event.isComposing) return null;
  const key=event.key;
  if (event.ctrlKey && key.toLowerCase()==="v") return null;
  if (event.ctrlKey && event.shiftKey && key.toLowerCase()==="c") return null;
  if (event.ctrlKey && key.length===1) {
    const code=key.toUpperCase().charCodeAt(0);
    if (code>=64 && code<=95) return String.fromCharCode(code-64);
    if (key===" ") return "\x00";
    if (key==="?") return "\x7f";
  }
  const modifiers=1+(event.shiftKey?1:0)+(event.altKey?2:0)+(event.ctrlKey?4:0);
  const final={ArrowUp:"A",ArrowDown:"B",ArrowRight:"C",ArrowLeft:"D",Home:"H",End:"F"}[key];
  if (final) return modifiers===1?`\x1b${activeSession()?.application_cursor?"O":"["}${final}`:`\x1b[1;${modifiers}${final}`;
  const tilde={Insert:2,Delete:3,PageUp:5,PageDown:6,F5:15,F6:17,F7:18,F8:19,F9:20,F10:21,F11:23,F12:24}[key];
  if (tilde) return `\x1b[${tilde}${modifiers===1?"":`;${modifiers}`}~`;
  const f={F1:"P",F2:"Q",F3:"R",F4:"S"}[key];
  if (f) return modifiers===1?`\x1bO${f}`:`\x1b[1;${modifiers}${f}`;
  if (key==="Tab") return event.shiftKey?"\x1b[Z":"\t";
  const control={Enter:"\r",Backspace:"\x7f",Escape:"\x1b"}[key];
  if (control) return (event.altKey?"\x1b":"")+control;
  if (!event.ctrlKey && Array.from(key).length===1) return (event.altKey?"\x1b":"")+key;
  return null;
}
$("session-screen").addEventListener("keydown",event=>{
  const text=terminalKey(event);
  if (text!==null) {event.preventDefault();event.stopPropagation();sendTerminal(text);}
});
$("session-screen").addEventListener("paste",event=>{
  event.preventDefault();event.stopPropagation();sendTerminal(event.clipboardData?.getData("text/plain")||"");
});
$("session-screen").addEventListener("compositionend",event=>sendTerminal(event.data));
$("session-send").addEventListener("submit",event=>{
  event.preventDefault();
  const session=activeSession();if (!session || $("session-send-button").disabled) return;
  const text=$("session-input").value.replace(/\r?\n/g,"\r")+"\r";
  if (text.length>65536 || session.queued+text.length>65536) {sendTerminal(text);return;}
  sendTerminal(text);$("session-input").value="";
});
$("session-interrupt").addEventListener("click",()=>sendTerminal("\x03"));
function scrollTerminal(lines) {
  const session=activeSession();if (!session || session.pollPaused) return;
  return perform("Reading terminal scrollback…",async()=>{
    const data=await localApi({op:"session_scroll",id:session.id,lines});acceptSession(data);
  });
}
$("session-scroll-up").addEventListener("click",()=>scrollTerminal(Math.min(500,(activeSession()?.scrollback||0)+100)));
$("session-live").addEventListener("click",()=>scrollTerminal(0));
$("session-resize").addEventListener("click",()=>perform("Resizing terminal…",async()=>{
  const session=activeSession();if (!session || !sensitiveEnabled()) return;
  if (!$("session-cols").reportValidity() || !$("session-rows").reportValidity()) return;
  const cols=Number($("session-cols").value),rows=Number($("session-rows").value);
  const data=await localApi({op:"session_resize",id:session.id,cols,rows});acceptSession(data);
}));
$("session-close").addEventListener("click",()=>{
  const session=activeSession();if (!session || !sensitiveEnabled() || state.busy) return;
  reviewOperation({expected:"RUN",execute:async confirmation=>{
    const data=await localApi({op:"session_close",id:session.id},confirmation);
    if (data.type!=="mutated") throw new Error("Unexpected close response. Inspect the server session list before retrying.");
    state.sessions.delete(session.id);state.activeSession=state.sessions.keys().next().value||null;
    renderSessions();notice(data.text);
  }},"Close terminal session","Stops this managed process / port-forward. Utility Pods are not deleted; delete them explicitly.",session.title||session.id,session.origin||"Managed session");
});
$("session-unmonitor").addEventListener("click",()=>{
  const session=activeSession();if (!session || state.busy) return;
  reviewOperation({expected:"RUN",uiOnly:true,execute:async()=>{
    state.sessions.delete(session.id);state.activeSession=state.sessions.keys().next().value||null;renderSessions();
    notice("Stopped monitoring only. The process may remain until its ~45-second lease expires, or while another pane monitors it. No process-close request was sent.");
  }},"Stop monitoring this session","Stops this pane's heartbeat, not the process. Close session instead to terminate it. Disconnected leases expire after about 45 seconds unless another pane keeps them alive.",session.title||session.id,session.origin||"Managed session");
});

const standalonePane=new URLSearchParams(window.location.search).get("pane")==="1";
$("split-open").hidden=standalonePane;
if (standalonePane) document.querySelector(".brand").href="/?pane=1";
$("split-open").addEventListener("click",()=>{
  if (standalonePane || state.busy) return;
  if (state.sessions.size) {notice("Close monitored terminal sessions before entering split mode; each new pane has its own leases.",true);return;}
  state.split=true;
  $("split-panes").replaceChildren();
  for (const name of ["Left","Right"]) {
    const frame=element("iframe");frame.src="/?pane=1";frame.title=`${name} independent cluster workspace`;
    $("split-panes").append(frame);
  }
  $("split-workspaces").hidden=false;document.body.classList.add("split-mode");
});
$("split-close").addEventListener("click",()=>{
  reviewOperation({expected:"RUN",uiOnly:true,execute:async()=>{
    $("split-panes").replaceChildren();$("split-workspaces").hidden=true;
    document.body.classList.remove("split-mode");state.split=false;render();
    notice("Split panes disconnected. Any remaining pane sessions expire when their leases are cleaned up; no sessions are relaunched.");
  }},"Disconnect split workspaces","Close pane sessions first if needed. Removing the panes disconnects them; their terminal processes may remain until the server's ~45-second lease cleanup. The original single workspace is preserved.","Both independent panes","Browser workspaces");
});

render();
void refresh();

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
const descriptions = {
  overview:"Cluster health, capacity and recent warning events.",
  metrics:"Live resource usage and historical cluster telemetry.",
  nodes: "Infrastructure at your fingertips.",
  pods: "Workloads, health and logs. All in one place.",
  deployments: "Keep an eye on every rollout.",
  namespaces: "Find the right space for your workloads.",
  resourcequotas: "Namespace budgets: hard limits, consumption and guarded editing.",
  argo: "Argo CD Applications and ApplicationSets, plus Argo Workflows. Read-only, discovered in the selected context.",
};
const actionInfo = {
  cordon: ["Cordon node", "Prevents new pods from being scheduled on this node."],
  uncordon: ["Uncordon node", "Allows new pods to be scheduled on this node."],
  drain: ["Drain node", "Cordons the node and evicts pods. Respects PodDisruptionBudgets and ignores DaemonSets.\nNo --force or --delete-emptydir-data. Timeout: 120 seconds.\nA failure may leave the node cordoned and some pods evicted."],
  restart: ["Restart deployment", "Requests a rolling restart. Command success means the restart was accepted, not that the rollout has completed."],
};
const state = {
  context: "", namespace: null, kind: "overview", rows: [], selected: null,
  busy: false, mutating: false, demo: false, failed: false, ready: false,
  pending: null, refreshSeconds: 15, refreshed: 0,
  overview:null, metrics:null, historyRange:"1h",
  contexts:[],
  quotaRow:null,
  argoSources:[], argoPartial:false, argoTarget:null,
};

const identity = (r) => r.namespace ? `${r.namespace}/${r.name}` : r.name;
const target = () => ({ context: state.context, namespace: state.namespace });
const selected = () => state.rows.find((row) => row.uid === state.selected);
const healthy = (r) => ["Ready", "Running", "Succeeded", "Available", "Active", "Synced / Healthy", "UpToDate"].includes(r.status);
const resourceRef = (r) => ({ name: r.name, namespace: r.namespace, uid: r.uid, status: "", summary: "", raw: {} });

function visible() {
  const query = $("filter").value.toLowerCase();
  return state.rows.filter((row) => `${identity(row)} ${row.status} ${row.summary}`.toLowerCase().includes(query));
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
    for (const button of document.querySelectorAll("[data-action]")) button.disabled = state.demo;
  }
  if (message) $("status").textContent = message;
}

async function api(request, confirmation = null) {
  const response = await fetch("/api/command", {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-Kube-Token": token },
    body: JSON.stringify({ request, confirmation }),
  });
  const text = await response.text();
  let data;
  try { data = JSON.parse(text); }
  catch { throw new Error(`Local server returned HTTP ${response.status}: ${text.slice(0, 1000)}`); }
  if (!response.ok) throw new Error(data.error || `HTTP ${response.status}`);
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
  const filtered = visible();
  if (!filtered.some((r) => r.uid === state.selected)) state.selected = filtered[0]?.uid ?? null;
  $("page-title").replaceChildren(document.createTextNode(titles[state.kind]));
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
  $("resource-stats").hidden = telemetry;
  $("resource-explorer").hidden = telemetry;
  $("telemetry").hidden = !telemetry;
  $("overview-view").hidden = state.kind!=="overview";
  $("metrics-view").hidden = state.kind!=="metrics";
  document.querySelectorAll("[data-kind]").forEach((button) => {
    button.classList.toggle("active", button.dataset.kind === state.kind);
    button.setAttribute("aria-current", button.dataset.kind === state.kind ? "page" : "false");
  });
  if (telemetry) { renderTelemetry(); return; }
  $("stat-total").textContent = state.rows.length;
  $("stat-healthy").textContent = state.rows.filter(healthy).length;
  $("stat-attention").textContent = state.rows.filter((r) => !healthy(r)).length;
  $("stat-scope").textContent = state.namespace || "All namespaces";
  $("resource-count").textContent = filtered.length;
  $("shown-count").textContent = `${filtered.length} of ${state.rows.length} returned resources${state.kind==="argo" && state.argoPartial?" · PARTIAL":""}`;
  $("rows").replaceChildren();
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
    tr.append(name, status, summary);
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
    button.disabled = state.demo || state.busy;
    if (action === "drain" || action === "restart") button.className = "risky";
    button.addEventListener("click", () => confirmAction(action));
    $("actions").append(button);
  }
  if (state.kind === "pods" || state.kind === "namespaces") {
    const button = document.createElement("button");
    button.textContent = state.kind === "pods" ? "View logs ↗" : "Use namespace ↵";
    button.disabled = state.busy;
    button.addEventListener("click", () => state.kind === "pods" ? logs() : useNamespace(row.name));
    $("actions").append(button);
  }
  if (state.kind === "resourcequotas") {
    const button=element("button","","Edit quota limits");
    button.disabled=state.busy;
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

function metricTable(headers, rows) {
  const wrapper=element("div","metric-table-wrap");
  const table=element("table");
  const thead=element("thead");
  const heading=element("tr");
  headers.forEach((text)=>heading.append(element("th","",text)));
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
    root.append(cards);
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
    const sort=$("metrics-sort").value;
    rows.sort((a,b)=>b[sort]-a[sort]);
    $("live-metrics").append(metricTable(["RESOURCE","CPU (CORES)","MEMORY (MiB)","SAMPLE TIME / WINDOW"],rows.map((row)=>[
      identity(row),row.cpu_cores.toFixed(3),(row.memory_bytes/1048576).toFixed(1),
      `${row.timestamp} ${row.window}${row.count?` · ${row.count} reported pods`:""}`,
    ])));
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
  if (state.kind==="overview") {
    const data=await api({op:"overview",target:target()});
    state.overview=data.overview;
  } else if (state.kind==="metrics") {
    const data=await api({op:"metrics",target:target(),range:state.historyRange});
    state.metrics=data.metrics;
  } else {
    const data = await api({ op: "fetch", target: target(), kind: state.kind });
    state.rows = data.rows;
    if (state.kind==="argo") {
      state.argoSources=data.sources;
      state.argoPartial=data.partial;
      state.argoTarget=JSON.stringify(target());
    }
  }
  state.refreshed = Date.now();
  render();
  $("status").textContent = state.demo ? "Offline demo · no cluster contacted" : state.kind==="argo" && state.argoPartial ? "Argo PARTIAL · some resource types unavailable; see API discovery details" : `Connected to ${state.context}`;
  $("updated").textContent = `Updated ${new Date().toLocaleTimeString()}`;
}

async function refresh() {
  await perform("Refreshing resources…", async () => {
    notice("");
    if (!state.ready) { await bootstrap(); } else { await fetchRows(); }
  });
}

async function switchKind(kind) {
  if (state.busy || state.kind === kind || !state.ready) return;
  state.kind = kind;
  state.argoSources=[];
  state.argoPartial=false;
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
  if (!row || state.busy || state.demo) return;
  const valid = state.kind === "nodes" ? ["cordon", "uncordon", "drain"] : state.kind === "deployments" ? ["restart"] : [];
  if (!valid.includes(action)) return;
  state.pending = { row: resourceRef(row), target: target(), kind: state.kind, action };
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
  if (!row || state.kind!=="resourcequotas" || state.busy) return;
  state.quotaRow=structuredClone(row);
  $("quota-target").textContent=`Context: ${state.context} · Quota: ${identity(row)}`;
  $("quota-entries").replaceChildren();
  $("quota-error").textContent=state.demo?"Offline demo: saving is disabled.":"";
  $("quota-review").disabled=state.demo;
  for (const [key,value] of Object.entries(row.raw.spec?.hard ?? {})) addQuotaEntry(key,value);
  $("quota-dialog").showModal();
}

function reviewQuota() {
  if (!state.quotaRow || state.demo) return;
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
  if (!pending || state.busy || $("confirm-input").value !== identity(pending.row)) return;
  const confirmation = $("confirm-input").value;
  $("confirm-dialog").close();
  state.pending = null;
  state.mutating = true;
  await perform("Operation running. Do not close this page…", async () => {
    notice("");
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

async function logs() {
  const row = selected();
  if (!row || state.kind !== "pods") return;
  await perform("Loading pod logs…", async () => {
    const data = await api({ op: "logs", target: target(), resource: resourceRef(row) });
    showText(`${identity(row)} · log snapshot · all containers`, data.text || "(No log output)");
    $("status").textContent = "Log snapshot loaded · last 300 lines per container";
  });
}

async function bootstrap() {
  const data = await api({ op: "bootstrap", preferred: null });
  state.context = data.current;
  state.namespace = data.namespace;
  state.demo = data.demo;
  state.refreshSeconds = data.refresh_seconds;
  state.contexts=data.contexts;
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
$("context-dialog").addEventListener("cancel",(event)=>{if(!state.ready)event.preventDefault();});
$("filter").addEventListener("input", render);
$("metrics-group").addEventListener("change",renderTelemetry);
$("metrics-sort").addEventListener("change",renderTelemetry);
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
$("full-details").addEventListener("click", inspect);
$("close-text").addEventListener("click", () => $("text-dialog").close());
$("cancel-action").addEventListener("click", () => $("confirm-dialog").close());
$("confirm-dialog").addEventListener("close", () => { state.pending = null; });
$("confirm-input").addEventListener("input", () => {
  $("confirm-action").disabled = !state.pending || $("confirm-input").value !== identity(state.pending.row);
});
$("confirm-input").addEventListener("keydown", (event) => { if (event.key === "Enter") void mutate(); });
$("confirm-action").addEventListener("click", mutate);
$("help").addEventListener("click", () => showText("Keyboard shortcuts", [
  "1 / 6             Overview / Metrics",
  "2 / 3 / 4 / 5    Nodes / Pods / Deployments / Namespaces",
  "↑ ↓ / j k        Select resource", "/                 Filter resources",
  "c / n             Focus context / namespace", "r                 Refresh",
  "Enter             Inspect / use namespace", "l                 Pod logs",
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
  else if (event.key==="6") void switchKind("metrics");
  else if (event.key==="7") void switchKind("resourcequotas");
  else if (event.key==="8") void switchKind("argo");
  else if (kinds[Number(event.key) - 2]) void switchKind(kinds[Number(event.key) - 2]);
  else if (event.key === "/") { event.preventDefault(); $("filter").focus(); }
  else if (event.key === "r") void refresh();
  else if (event.key === "c") $("context").focus();
  else if (event.key === "n") $("namespace").focus();
  else if (event.key === "l") void logs();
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
  if (state.mutating) { event.preventDefault(); event.returnValue = ""; }
});
setInterval(() => {
  if (state.ready && !state.busy && !state.failed && !document.hidden &&
      !document.querySelector("dialog[open]") && Date.now() - state.refreshed >= state.refreshSeconds * 1000) {
    void refresh();
  }
}, 1000);
render();
void refresh();

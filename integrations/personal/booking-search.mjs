// Only the public TouchBistro search widget is eligible. The checkout and customer form
// are separate steps. An opaque stepper button must belong to the observed guest widget.
export function searchClickUrl(decision) {
  if (decision?.action !== "browser_click") return null;
  return /^browser_click on (https:\/\/www\.tbdine\.com\/book\/restaurant\/[a-z0-9-]+(?:\?[^\s#]*)?) using observed control /i.exec(decision.detail || "")?.[1] || null;
}

export function isSearchControl(decision, result) {
  const url = searchClickUrl(decision);
  const obs = result?.observation || result;
  if (!url || obs?.url !== url || !obs.document_id) return false;
  const label = decision.detail.slice(("browser_click on " + url + " using observed control ").length);
  const clean = s => (s || "").replace(/\p{Co}/gu,"").trim();
  const controls = obs.controls || [];
  const items = result.matches?.items || [];
  const names = [...controls.map(c=>clean(c.name)), ...items.map(c=>clean(c.text))];
  const searchForm = names.includes("Find a table") && names.some(s=>/^\d+ guests?$/i.test(s));
  const time = /^(?:1[0-2]|[1-9]):[0-5]\d [AP]M$/i;
  const onForm = c => c.document_id === obs.document_id && !c.href;
  const candidate = controls.filter(c=>c.name && (c.name === label || c.ref === label ||
    ("backend=" + c.backend_node_id + "@" + c.document_id) === label));
  if (searchForm && candidate.length === 1 && onForm(candidate[0])) {
    const c = candidate[0], name = clean(c.name);
    if (c.tag === "BUTTON" && (name === "Find a table" || /^\d+ guests?$/i.test(name) || time.test(name))) return true;
    if (c.tag === "A" && time.test(name) && controls.filter(other=>other.tag === "A" && !other.href && time.test(clean(other.name))).length >= 3) return true;
  }
  const matched = items.filter(i=>i.ref === label || (i.text && clean(i.text) === clean(label)));
  if (matched.length !== 1) return false;
  const item = matched[0];
  if (item.visible !== true || item.disabled || !item.ref?.endsWith("@" + obs.document_id)) return false;
  const contexts = item.ancestor_context || [];
  if (item.tag === "a" && time.test(clean(item.text))) {
    return contexts.some(a=>a.tag === "ul" && a.text.split("\n").length >= 3 && a.text.split("\n").every(t=>time.test(t.trim()))) &&
      contexts.some(a=>/^Time\s+/.test(a.text));
  }
  if (item.tag !== "button") return false;
  if (clean(item.text) === "Find a table") return contexts.some(a=>a.text?.trim() === "Find a table");
  if (time.test(clean(item.text))) return contexts.some(a=>/^Time\s+(?:1[0-2]|[1-9]):[0-5]\d [AP]M$/i.test(clean(a.text)));
  if (/^\d+ guests?$/i.test(clean(item.text))) return contexts.some(a=>/^Party Size\s+\d+ guests?\b/.test(clean(a.text)));
  if (contexts.some(a=>a.tag === "tb-input-range" && /^(Adults|Minors)\s+\d+$/i.test(a.text)))
    return !clean(item.text) || /^[-+−]$/.test(clean(item.text));
  if (clean(item.text) === "Apply")
    return item.ancestor_context?.some(a=>/^Adults\s+\d+\s+Minors\s+\d+\b/.test(a.text)) || false;
  return false;
}

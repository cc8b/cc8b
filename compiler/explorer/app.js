"use strict";
const $ = (id) => document.getElementById(id);
const source = $("source");
const storageKey = "eightbit-explorer-v1";
let examples = [];
let result = null;
let lastCompiled = "";
let sourceName = "byte_kernels.c";
let pendingCompile = null;
let diagnostic = null;
let diagnosticSnapshot = "";
let leaveEditor = false;
let toastTimer;

function text(tag, value, className) {
  const element = document.createElement(tag);
  element.textContent = value;
  if (className) element.className = className;
  return element;
}
function toast(message) {
  $("toast").textContent = message;
  $("toast").hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { $("toast").hidden = true; }, 2400);
}
function status(message, state = "idle") {
  $("status").textContent = message;
  $("status-dot").className = `status-dot ${state}`;
}
function policy() {
  return $("policy").value === "candidate" ? `candidate:${$("candidate").value}` : $("policy").value;
}
function options() {
  const params = new URLSearchParams({
    target: $("target").value, contracts: "1", opt: $("optimization").value, entry: $("roots").value.trim(),
    profile: $("profile").checked ? "1" : "0",
    debug: $("debug").checked ? "1" : "0", baseline: $("baseline").checked ? "1" : "0",
  });
  if ($("target").value === "6502") params.set("policy", policy());
  return params;
}
function signature() { return source.value + "\0" + options().toString(); }
function persist() {
  try { localStorage.setItem(storageKey, JSON.stringify({ source: source.value, sourceName, options: { ...Object.fromEntries(options()), policy: policy() } })); }
  catch { /* Private browser storage can be unavailable; editing still works. */ }
}
function updateEditor() {
  const count = source.value.split("\n").length;
  $("source-lines").textContent = Array.from({ length: count }, (_, i) => i + 1).join("\n");
  $("source-size").textContent = `${new TextEncoder().encode(source.value).length.toLocaleString()} B`;
  $("source-name").textContent = sourceName;
  updatePosition();
}
function updatePosition() {
  const prefix = source.value.slice(0, source.selectionStart);
  $("source-position").textContent = `Ln ${prefix.split("\n").length}, Col ${Array.from(prefix.split("\n").at(-1)).length + 1}`;
}
function markStale(stale) {
  $("stale").hidden = !stale;
  // A stale comparison would appear above the editor without a warning.
  $("contract-panel").hidden = stale || !result?.contracts;
}
function changed() {
  updateEditor();
  persist();
  const stale = result && signature() !== lastCompiled;
  markStale(stale);
  refreshDiagnostic();
  if (!pendingCompile) status(stale ? "Source or options changed · compile to refresh" : "Ready to compile", "idle");
}
function updateControls() {
  const z80 = $("target").value === "z80";
  const cpu = z80 ? "Z80" : "6502";
  const noOptimize = $("optimization").value === "0";
  $("policy-label").hidden = z80;
  $("policy").disabled = z80 || noOptimize;
  $("baseline").disabled = noOptimize;
  $("profile-label").hidden = !z80;
  $("profile").disabled = !z80 || noOptimize;
  $("candidate").disabled = z80 || noOptimize;
  $("candidate-label").hidden = $("policy").value !== "candidate" || noOptimize || z80;
  $("target-label").textContent = z80 ? cpu : "NMOS 6502";
  $("pipeline-target").textContent = cpu;
  $("assembly-title").textContent = `${cpu} assembly`;
  $("assembly-format").textContent = `${z80 ? "Pasmo" : "ca65"} · little endian`;
  $("cycles-heading").textContent = z80 ? "T-states" : "Cycles";
  $("selection-heading").hidden = z80;
  $("storage-heading").textContent = z80 ? "Frame" : "Scratch";
  for (const section of ["help", "note"]) {
    $(`${section}-6502`).hidden = z80;
    $(`${section}-z80`).hidden = !z80;
  }
}

function switchTarget() {
  // Never relabel an earlier listing, even when the next compilation fails.
  result = null;
  $("assembly").textContent = "";
  $("assembly-lines").textContent = "";
  $("assembly-size").textContent = "No output yet";
  $("copy-assembly").disabled = $("download-assembly").disabled = true;
  $("assembly-mode").replaceChildren(new Option("Selected output", "output"));
  $("results-title").textContent = "Function costs";
  document.querySelectorAll(".contract-column, .baseline-column").forEach((th) => { th.hidden = true; });
  $("function-stats").replaceChildren();
  $("totals").replaceChildren();
  $("baseline-note").hidden = true;
  $("contract-panel").hidden = true;
  updateControls();
  changed();
  compile();
}

const mosTokens = /(;[^\n]*|^[ \t]*\.[a-zA-Z]+\b|^[\w@.]+:|\b(?:lda|ldx|ldy|sta|stx|sty|adc|sbc|asl|lsr|rol|ror|and|ora|eor|cmp|cpx|cpy|clc|sec|cld|tax|tay|txa|tya|inx|iny|dex|dey|inc|dec|bcc|bcs|beq|bne|bmi|bpl|bvc|bvs|jmp|jsr|rts|pha|pla)\b|\$[\da-fA-F]+|#\d+)/gm;
const z80Tokens = /;[^\n]*|^[\w.]+:|^[\w.]+(?=\s+equ\b)|\b(?:equ|org|defs|db|dw)\b|\b(?:af|bc|de|hl|ix|iy|sp|[abcdehlir])\b|\b(?:nz|nc|po|pe|z|m|p)\b|\b(?:adc|add|and|bit|call|ccf|cp|cpl|daa|dec|di|djnz|ei|ex|exx|halt|inc|jp|jr|ld|lddr?|ldir?|neg|nop|or|pop|push|res|ret|rl|rla|rlc|rlca|rr|rra|rrc|rrca|sbc|scf|set|sla|sra|srl|sub|xor)\b|\$[\da-f]+|\b\d+\b/gim;
function highlightAssembly(assembly, z80) {
  const fragment = document.createDocumentFragment();
  // Every source fragment enters the DOM through textContent, including labels
  // and diagnostics; C strings cannot create HTML in the workbench.
  const pattern = z80 ? z80Tokens : mosTokens;
  let start = 0;
  for (const match of assembly.matchAll(pattern)) {
    fragment.append(document.createTextNode(assembly.slice(start, match.index)));
    const token = match[0];
    let kind = "op";
    if (token.startsWith(";")) kind = "comment";
    else if (token.endsWith(":") || (z80 && assembly[match.index - 1] === "\n")) kind = "label";
    else if (token.trim().startsWith(".") || (z80 && /^(equ|org|defs|db|dw)$/i.test(token))) kind = "directive";
    else if (/^[#$\d]/.test(token)) kind = "number";
    else if (z80 && /^(af|bc|de|hl|ix|iy|sp|[abcdehlir]|nz|nc|po|pe|z|m|p)$/i.test(token)) kind = "register";
    fragment.append(text("span", token, `asm-${kind}`));
    start = match.index + token.length;
  }
  fragment.append(document.createTextNode(assembly.slice(start)));
  $("assembly").replaceChildren(fragment);
  $("assembly-lines").textContent = assembly.split("\n").map((_, i) => i + 1).join("\n");
}
function visibleOutput() {
  switch ($("assembly-mode").value) {
    case "baseline": return result?.baseline;
    case "without": return result?.contracts?.without;
    default: return result?.output;
  }
}
function codeBytes(output) {
  return result.target === "z80" ? output.code_bytes : output.functions.reduce((sum, f) => sum + f.bytes, 0);
}
function formatNumber(value) { return value == null ? "—" : value.toLocaleString(); }
function showAssembly() {
  const output = visibleOutput();
  if (!output?.assembly) return;
  const z80 = result.target === "z80";
  highlightAssembly(output.assembly, z80);
  // Z80 starts with a potentially long list of EQU definitions. Keep them
  // accessible above the code and preserve the original assembly on export.
  const pane = $("assembly").parentElement;
  const codeStart = z80 ? Array.from($("assembly").querySelectorAll(".asm-label"))
    .find(label => label.textContent === "__cc8b_code_start:") : null;
  pane.scrollTop = codeStart ? Math.max(0, codeStart.offsetTop - 4) : 0;
  const without = $("assembly-mode").value === "without";
  $("toggle-contracts").setAttribute("aria-pressed", String(without));
  $("toggle-contracts").textContent = without ? "View with contracts" : "View without contracts";
  pane.scrollLeft = 0;
  const storage = z80 ? `${formatNumber(output.ram_bytes)} RAM B` : `${formatNumber(output.data_bytes)} data B`;
  const profile = output.profile_applied ? " · Profile applied" : "";
  $("assembly-size").textContent = `${formatNumber(codeBytes(output))} code B · ${storage}${profile}`;
  showStats(output);
}
function contractDelta(selected, without) {
  if (selected == null || without == null) return "—";
  if (selected === without) return "Same size";
  return formatNumber(Math.abs(selected - without)) + (selected < without ? " B smaller" : " B larger");
}
function comparisonError(message) {
  try { return JSON.parse(message).diagnostic.message; } catch { return message; }
}
// Z80 helpers and the failure trap are emitted once, outside the functions.
function sharedBytes(output) {
  if (output.code_bytes == null || output.functions.some(fn => fn.bytes == null)) return null;
  return output.code_bytes - output.functions.reduce((sum, fn) => sum + fn.bytes, 0);
}
function showContracts() {
  const c = result.contracts;
  if (!c) return;
  const guards = result.output.guards;
  $("shared-cost").hidden = true;
  $("contract-counts").textContent = c.error ? "" : `Source · ${c.prove} prove · ${c.assert} assert · ${c.assume} assume`;
  $("toggle-contracts").hidden = !c.without?.assembly;
  const error = c.error || c.without?.error;
  if (error) {
    $("contract-size").textContent = "Comparison unavailable";
    $("contract-cost").textContent = comparisonError(error);
    return;
  }
  const selected = codeBytes(result.output);
  const without = codeBytes(c.without);
  $("contract-size").textContent = `With contracts ${formatNumber(selected)} B · Without ${formatNumber(without)} B`;
  const checkCount = `${guards} runtime guard${guards === 1 ? "" : "s"}`;
  $("contract-cost").textContent = `${contractDelta(selected, without)} with contracts · ${checkCount}`;
  if (result.target === "z80") {
    const shared = sharedBytes(result.output);
    const other = sharedBytes(c.without);
    if (shared != null && other != null && (shared || other)) {
      $("shared-cost").textContent = `Shared helpers and traps · ${formatNumber(shared)} B with contracts · ${formatNumber(other)} B without`;
      $("shared-cost").hidden = false;
    }
  }
}
function showStats(output) {
  const z80 = result.target === "z80";
  const functions = output.functions;
  // Keep byte deltas relative to the selected build. Alternate listings
  // have their own timing, function set and storage requirements.
  const selected = output === result.output;
  const baseline = selected && result.baseline?.functions;
  const without = selected && result.contracts?.without?.functions;
  const modeName = $("assembly-mode").selectedOptions[0].textContent;
  $("results-title").textContent = selected ? "Function costs" : `Function costs · ${modeName}`;
  document.querySelectorAll(".contract-column").forEach((element) => { element.hidden = !without; });
  document.querySelectorAll(".baseline-column").forEach((element) => { element.hidden = !baseline; });
  const body = $("function-stats");
  body.replaceChildren();
  for (const fn of functions) {
    const row = document.createElement("tr");
    const name = text("td", "", "function-name");
    const button = text("button", fn.name, "function-button");
    button.title = `Use ${fn.name} as the entry root`;
    button.addEventListener("click", () => { $("roots").value = fn.name; changed(); toast(`Entry root: ${fn.name}`); });
    name.append(button);
    const time = z80 ? fn.t_states : fn.cycles;
    const dynamic = time == null && fn.instructions != null;
    const timing = text("td", dynamic ? "dynamic" : formatNumber(time), dynamic ? "numeric dynamic" : "numeric");
    timing.title = dynamic ? "Run representative inputs to measure this function."
      : time == null ? "Timing unavailable." : "Static timing includes the return instruction.";
    row.append(name, text("td", formatNumber(fn.bytes), "numeric"),
      text("td", formatNumber(fn.instructions), "numeric"), timing);
    if (without) {
      const other = without.find((f) => f.name === fn.name);
      const delta = fn.bytes != null && other?.bytes != null ? fn.bytes - other.bytes : 0;
      const style = delta < 0 ? "saved" : delta > 0 ? "regressed" : "";
      row.append(text("td", formatNumber(other?.bytes), "numeric"),
        text("td", contractDelta(fn.bytes, other?.bytes), "numeric " + style));
    }
    if (baseline) {
      const previous = baseline.find((f) => f.name === fn.name);
      row.append(text("td", formatNumber(previous?.bytes), "numeric"));
      const saved = previous?.bytes != null && fn.bytes != null ? previous.bytes - fn.bytes : null;
      row.append(text("td", saved === null ? "—" : saved === 0 ? "—" : `${saved > 0 ? "−" : "+"}${Math.abs(saved).toLocaleString()} B`, `numeric ${saved >= 0 ? "saved" : "regressed"}`));
    }
    if (z80) {
      row.append(text("td", `${fn.frame_bytes} B`, "numeric"), text("td", `${fn.arguments} B`, "numeric"));
    } else {
      row.append(text("td", `${fn.scratch} B`, "numeric"), text("td", `${fn.arguments} B`, "numeric"));
      const selection = text("td", fn.selection, "selection-name");
      const candidate = text("span", `${fn.candidate} / ${fn.candidates - 1}`, "candidate-tag");
      candidate.title = `Selected candidate ${fn.candidate}; ${fn.candidates} available (indices 0–${fn.candidates - 1})`;
      selection.append(candidate);
      row.append(selection);
    }
    body.append(row);
  }
  if (!functions.length) {
    const cell = text("td", "No reachable functions were emitted.", "empty-cell");
    cell.colSpan = document.querySelectorAll("#cost-headings th:not([hidden])").length;
    const row = document.createElement("tr"); row.append(cell); body.append(row);
  }
  $("totals").replaceChildren();
  const totals = [[functions.length, functions.length === 1 ? "function" : "functions"], [codeBytes(output), "code B"],
    [output.data_bytes, z80 ? "object B" : "data B"]];
  if (z80) totals.push([output.ram_bytes, "static RAM B"]);
  for (const [number, label] of totals) {
    const item = document.createElement("span"); item.append(text("strong", formatNumber(number)), document.createTextNode(label)); $("totals").append(item);
  }
  $("baseline-note").hidden = !result.baseline?.error;
  if (result.baseline?.error) {
    const message = comparisonError(result.baseline.error);
    $("baseline-note").textContent = `Selected output is valid; O0 comparison unavailable: ${message}`;
  }
}
function refreshDiagnostic() {
  if (!diagnostic || $("diagnostics").hidden) return;
  const earlierSource = diagnosticSnapshot !== signature();
  $("diagnostic-message").textContent = (earlierSource ? "This diagnostic belongs to an earlier source snapshot. Compile again to check your current edits.\n\n" : "") + (diagnostic.line ? `${diagnostic.line}:${diagnostic.column}: ` : "") + diagnostic.message;
  $("jump-error").hidden = !diagnostic.line || earlierSource;
}
function showError(data, snapshot = signature()) {
  diagnostic = data.diagnostic || { message: "An unexpected server response was received." };
  diagnosticSnapshot = snapshot;
  $("diagnostics").hidden = false;
  refreshDiagnostic();
  markStale(Boolean(result));
}
async function compile() {
  // Target changes can arrive while a previous request is still compiling.
  pendingCompile?.abort();
  pendingCompile = null;
  $("compile").disabled = false;
  $("compile-label").textContent = "Compile";
  if (!source.value.trim()) { showError({ diagnostic: { message: "Enter a C function or load an example first." } }); status("No source to compile", "error"); return; }
  const request = new AbortController();
  pendingCompile = request;
  $("compile").disabled = true;
  $("compile-label").textContent = "Compiling…";
  $("diagnostics").hidden = true;
  $("compile-time").textContent = "";
  status("Compiling locally…", "busy");
  const snapshot = signature();
  persist();
  try {
    const response = await fetch(`/api/compile?${options()}`, { method: "POST", signal: request.signal, headers: { "Content-Type": "text/plain; charset=utf-8" }, body: source.value });
    const data = await response.json();
    if (pendingCompile !== request) return;
    if (!response.ok || !data.ok) { showError(data, snapshot); status("Compilation failed · source preserved", "error"); return; }
    result = data;
    lastCompiled = snapshot;
    $("assembly-mode").replaceChildren(new Option("Selected output", "output"));
    if (result.contracts?.without?.assembly) $("assembly-mode").append(new Option("Without contracts", "without"));
    if (result.baseline?.assembly) $("assembly-mode").append(new Option("O0 baseline", "baseline"));
    $("copy-assembly").disabled = false;
    $("download-assembly").disabled = false;
    $("version").textContent = `v${result.version}`;
    showContracts(); showAssembly();
    markStale(signature() !== lastCompiled);
    $("compile-time").textContent = `${result.elapsed_ms} ms · compiler time`;
    status(signature() === lastCompiled ? "Compilation complete" : "Compilation complete · newer edits not compiled", signature() === lastCompiled ? "success" : "idle");
  } catch (error) {
    if (pendingCompile !== request) return;
    showError({ diagnostic: { message: `Could not reach the local compiler. Check that eightbit-explorer is running. ${error.message}` } }, snapshot);
    status("Connection unavailable · source preserved", "error");
  } finally {
    if (pendingCompile === request) {
      pendingCompile = null;
      $("compile").disabled = false;
      $("compile-label").textContent = "Compile";
    }
  }
}
function download(content, filename, mime = "text/plain") {
  const link = document.createElement("a");
  link.href = URL.createObjectURL(new Blob([content], { type: mime }));
  link.download = filename; link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
}
function indent(event) {
  if (event.key === "Escape") { leaveEditor = true; return; }
  if (event.key !== "Tab") { leaveEditor = false; return; }
  if (leaveEditor) { leaveEditor = false; return; }
  event.preventDefault();
  const start = source.selectionStart, end = source.selectionEnd;
  if (start === end && !event.shiftKey) {
    source.setRangeText("    ", start, end, "end");
  } else {
    const lineStart = source.value.slice(0, start).lastIndexOf("\n") + 1;
    const region = source.value.slice(lineStart, end);
    let firstDelta = 0, delta = 0;
    const changedLines = region.split("\n").map((line, index) => {
      const removed = event.shiftKey ? (line.match(/^(?: {1,4}|\t)/)?.[0].length || 0) : 0;
      const difference = event.shiftKey ? -removed : 4;
      if (index === 0) firstDelta = difference;
      delta += difference;
      return event.shiftKey ? line.slice(removed) : "    " + line;
    }).join("\n");
    source.setRangeText(changedLines, lineStart, end, "preserve");
    source.setSelectionRange(Math.max(lineStart, start + firstDelta), Math.max(lineStart, end + delta));
  }
  changed();
}
source.addEventListener("input", changed);
source.addEventListener("keydown", indent);
source.addEventListener("scroll", () => { $("source-lines").scrollTop = source.scrollTop; });
for (const event of ["click", "keyup", "select"]) source.addEventListener(event, updatePosition);
for (const id of ["optimization", "policy", "candidate", "roots", "debug", "baseline", "profile"]) {
  $(id).addEventListener("change", () => { updateControls(); changed(); });
}
$("target").addEventListener("change", switchTarget);
$("roots").addEventListener("input", changed);
$("compile").addEventListener("click", compile);
document.addEventListener("keydown", (event) => { if ((event.metaKey || event.ctrlKey) && event.key === "Enter") { event.preventDefault(); compile(); } });
$("help-toggle").addEventListener("click", () => { $("help").hidden = !$("help").hidden; $("help-toggle").setAttribute("aria-expanded", String(!$("help").hidden)); });
$("assembly-mode").addEventListener("change", showAssembly);
$("toggle-contracts").addEventListener("click", () => {
  $("assembly-mode").value = $("assembly-mode").value === "without" ? "output" : "without";
  showAssembly();
});
$("download-source").addEventListener("click", () => download(source.value, sourceName));
$("download-assembly").addEventListener("click", () => {
  const output = visibleOutput();
  if (!output) return;
  const cpu = result.target === "z80" ? "-z80" : "";
  const suffix = { output: "", baseline: "-O0", without: "-without-contracts" }[$("assembly-mode").value];
  download(output.assembly, sourceName.replace(/\.[^.]+$/, "") + cpu + suffix + ".asm");
});
$("copy-assembly").addEventListener("click", async () => { try { await navigator.clipboard.writeText(visibleOutput().assembly); toast("Assembly copied"); } catch { toast("Clipboard unavailable. Use the download button."); } });
$("jump-error").addEventListener("click", () => {
  if (!diagnostic?.line || diagnosticSnapshot !== signature()) return;
  const lines = source.value.split("\n");
  const linePrefix = Array.from(lines[diagnostic.line - 1] || "").slice(0, diagnostic.column - 1).join("");
  const start = lines.slice(0, diagnostic.line - 1).reduce((n, line) => n + line.length + 1, 0) + linePrefix.length;
  source.focus(); source.setSelectionRange(start, Math.min(source.value.length, start + 1)); source.scrollTop = Math.max(0, (diagnostic.line - 4) * 21); updatePosition();
});
$("import-button").addEventListener("click", () => $("import-file").click());
$("import-file").addEventListener("change", async (event) => {
  const file = event.target.files[0]; if (!file) return;
  if (file.size > 65536) { toast("The explorer accepts C files up to 64 KiB."); event.target.value = ""; return; }
  if (source.value.trim() && !confirm("Replace the current source with this file? Download your source first if you want to keep it.")) { event.target.value = ""; return; }
  source.value = await file.text(); sourceName = file.name; $("roots").value = ""; changed(); event.target.value = "";
});
$("examples").addEventListener("change", () => {
  const example = examples.find((example) => example.id === $("examples").value);
  $("examples").value = "";
  if (!example) return;
  if (source.value.trim() && !confirm(`Replace the current source with “${example.name}”? Download your source first if you want to keep it.`)) return;
  source.value = example.source;
  sourceName = { effects: "contract_effects.c", digits: "z80_digits.c", cfg: "cfg_expressions.c",
    loops: "loop_kernels.c", contracts: "contracts.c", arrays: "array_kernels.c", ranges: "range_kernels.c",
    control: "control_flow.c" }[example.id] || example.id + "_kernels.c";
  $("roots").value = "";
  if (example.target) $("target").value = example.target;
  switchTarget();
});
async function initialize() {
  let saved;
  try { saved = JSON.parse(localStorage.getItem(storageKey)); } catch { /* No saved session. */ }
  if (saved && typeof saved.source === "string") {
    source.value = saved.source;
    sourceName = typeof saved.sourceName === "string" ? saved.sourceName : "workbench.c";
    const settings = saved.options || {};
    $("target").value = settings.target === "z80" ? "z80" : "6502";
    $("optimization").value = settings.opt === "0" ? "0" : "1";
    $("profile").checked = settings.profile !== "0";
    $("debug").checked = settings.debug === "1"; $("baseline").checked = settings.baseline !== "0";
    $("roots").value = typeof settings.entry === "string" ? settings.entry : "";
    if (typeof settings.policy === "string" && /^candidate:\d+$/.test(settings.policy)) { $("policy").value = "candidate"; $("candidate").value = settings.policy.split(":")[1]; }
    else if (["best", "fastest", "generic"].includes(settings.policy)) $("policy").value = settings.policy;
  } else { saved = null; }
  updateControls(); updateEditor();
  try {
    const response = await fetch("/api/examples");
    if (!response.ok) throw new Error("Example request failed.");
    examples = (await response.json()).examples;
    for (const example of examples) $("examples").append(new Option(example.name, example.id));
    if (!saved) { source.value = examples[0].source; updateEditor(); }
    await compile();
  } catch (error) { status("Could not load examples. You can still edit and compile source.", "error"); }
}
initialize();

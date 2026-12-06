chrome.runtime.sendMessage({ type: "health" }).then((r) => {
  const el = document.getElementById("status");
  el.textContent = r && r.ok ? "La app está conectada." : (r && r.error) || "Sin respuesta";
  el.className = r && r.ok ? "ok" : "warn";
});
document.getElementById("opts").addEventListener("click", () => chrome.runtime.openOptionsPage());

async function aheadNow(mode) {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  const r = await chrome.runtime.sendMessage({ type: "plan-now", mode, tabId: tab && tab.id });
  const el = document.getElementById("aheadStatus");
  el.textContent = !r || !r.ok ? (r && r.error) || "Sin respuesta" : r.queued ? `${r.queued} lecciones en camino a la app.` : "Nada nuevo: esas lecciones ya están preparadas o en cola.";
}
document.getElementById("aheadModule").addEventListener("click", () => aheadNow("module"));
document.getElementById("aheadCourse").addEventListener("click", () => aheadNow("course"));
chrome.runtime.sendMessage({ type: "ahead-status" }).then((r) => {
  if (r && r.ok && (r.pending || r.running)) document.getElementById("aheadStatus").textContent = `Leyendo lecciones: faltan ${r.pending}.`;
});

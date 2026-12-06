chrome.runtime.sendMessage({ type: "health" }).then((r) => {
  const el = document.getElementById("status");
  el.textContent = r && r.ok ? "La app está conectada." : (r && r.error) || "Sin respuesta";
  el.className = r && r.ok ? "ok" : "warn";
});
document.getElementById("opts").addEventListener("click", () => chrome.runtime.openOptionsPage());

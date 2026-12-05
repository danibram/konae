const form = document.querySelector("form");
const status = document.querySelector("#status");
async function search() {
  const term = form.elements.term.value.trim();
  if (!term) return;
  await miniapp.actions.call("routes.samples", {});
  const query = '"' + term.replaceAll('"', '""') + '"';
  const rows = await miniapp.actions.call("routes.search", { query });
  document.querySelector("ul").replaceChildren(...rows.map(({ title }) => {
    const item = document.createElement("li");
    item.textContent = title;
    return item;
  }));
  status.textContent = rows.length + (rows.length === 1 ? " ruta" : " rutas");
}
function run() { search().catch(error => { status.textContent = error.message; }); }
form.addEventListener("submit", event => { event.preventDefault(); run(); });
run();

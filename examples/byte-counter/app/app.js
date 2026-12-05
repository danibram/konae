const form = document.querySelector("form");
async function read() {
  const response = await fetch("./api/measure", { method: "POST", body: form.elements.sample.value });
  if (!response.ok) throw new Error("La Function devolvió HTTP " + response.status);
  const { bytes } = await response.json();
  document.querySelector("output").textContent = bytes + " bytes";
  const [summary] = await miniapp.actions.call("receipts.summary", {});
  document.querySelector("#receipts").textContent = summary.deliveries + (summary.deliveries === 1 ? " entrega, " : " entregas, ") + summary.bytes + (summary.bytes === 1 ? " byte" : " bytes");
}
function run() { read().catch(error => { document.querySelector("#status").textContent = error.message; }); }
form.addEventListener("submit", event => { event.preventDefault(); run(); });
run();

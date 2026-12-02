import content from "./message.json";

const message: string = content.message;
document.querySelector("#app")!.textContent = message;

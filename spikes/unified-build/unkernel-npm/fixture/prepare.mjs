import { writeFileSync } from "node:fs";

writeFileSync("message.json", JSON.stringify({ message: "App compilada en Unkernel" }));

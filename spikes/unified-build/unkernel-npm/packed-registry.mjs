import path from "node:path";
import { pathToFileURL } from "node:url";
import { createKernel, directBackend, MemoryFs } from "unkernel/node";
import wasm from "unkernel/unkernel.wasm" with { type: "file" };
import { probe } from "./cold-registry.mjs";

const [fixture, distro, tools] = process.argv.slice(2);
if (!tools) throw Error("Pass fixture directory, Debian .erofs and node-tools.tgz");
const kernel = new Uint8Array(await Bun.file(wasm).arrayBuffer());
await probe({ createKernel: options => createKernel({ ...options, kernel }), directBackend, MemoryFs },
  distro, tools, pathToFileURL(path.resolve(fixture) + "/"));

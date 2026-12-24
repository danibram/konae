import { tasks } from "/servers/handlers.mjs";
process.stdout.write(await (await tasks()(new Request("http://localhost/api/compute"), {})).text());

// workerd cannot open a SQLite file, so this server only answers the tasks that use no rows.
import { tasks } from "./handlers.mjs";
const handle = tasks();
export default { fetch: (request) => handle(request, {}) };

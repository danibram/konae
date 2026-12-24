import { records, tasks } from "./handlers.js";
const routes = { "/api/records/public": records("public"), "/api/records/member": records("member") };
const other = tasks();
export const handle = (request, context) => (routes[new URL(request.url).pathname] ?? other)(request, context);

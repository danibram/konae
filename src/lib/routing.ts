export type Route =
  | { screen: "projects" }
  | { screen: "editor"; projectId: string }
  | { screen: "not-found"; what: "page" | "project"; path: string };

export function parseRoute(pathname: string): Route {
  if (pathname === "/" || pathname === "") return { screen: "projects" };
  const match = /^\/app\/([^/?#]+)/.exec(pathname);
  if (!match) return { screen: "not-found", what: /^\/app\/?$/.test(pathname) ? "project" : "page", path: pathname };
  try {
    return { screen: "editor", projectId: decodeURIComponent(match[1]) };
  } catch {
    return { screen: "not-found", what: "project", path: pathname };
  }
}

export function routePath(route: Route): string {
  if (route.screen === "not-found") return route.path;
  return route.screen === "editor" ? `/app/${encodeURIComponent(route.projectId)}` : "/";
}

export function pushRoute(route: Route, history: Pick<History, "pushState"> = window.history): void {
  const path = routePath(route);
  if (typeof location !== "undefined" && location.pathname === path) return;
  history.pushState({}, "", path);
}

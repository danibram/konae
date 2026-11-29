import { lazy, Suspense, useEffect, useState } from "react";
import { BootShell } from "./components/BootShell";
import { useOwnerSession } from "./components/owner-session";
import { platformAccessHref } from "./components/owner-session";
import { parseRoute } from "./lib/routing";

const ProjectListScreen = lazy(() => import("./components/ProjectListScreen").then((module) => ({ default: module.ProjectListScreen })));
const EditorApp = lazy(() => import("./EditorApp").then((module) => ({ default: module.EditorApp })));
const PlatformAccess = lazy(() => import("./components/PlatformAccess").then((module) => ({ default: module.PlatformAccess })));
const LocalFirstRun = lazy(() => import("./components/LocalFirstRun").then((module) => ({ default: module.LocalFirstRun })));
const UsagePage = lazy(() => import("./components/UsagePage").then((module) => ({ default: module.UsagePage })));
const DesignSystem = lazy(() => import("./components/DesignSystem").then((module) => ({ default: module.DesignSystem })));

export function App() {
  const path = window.location.pathname;
  if (path === "/platform-access") return <Suspense fallback={<main className="platform-page" aria-busy="true" />}><PlatformAccess /></Suspense>;
  if (path === "/local") return <Suspense fallback={<main className="local-first-run" aria-busy="true">Opening local app…</main>}><LocalFirstRun /></Suspense>;
  if (path === "/design-system") return <DesignSystemRoute />;
  return <AuthenticatedApp />;
}

function DesignSystemRoute() {
  const [session] = useOwnerSession();
  return <Suspense fallback={<BootShell kind="design-system" ownerSession={session} />}><DesignSystem ownerSession={session} /></Suspense>;
}

function AuthenticatedApp() {
  const path = window.location.pathname;
  const [session, refresh] = useOwnerSession();
  const [route, setRoute] = useState(() => parseRoute(path));

  useEffect(() => {
    const update = () => setRoute(parseRoute(window.location.pathname));
    window.addEventListener("popstate", update);
    return () => window.removeEventListener("popstate", update);
  }, []);

  useEffect(() => {
    if (session.state === "signed-out") {
      const returnTo = `${window.location.pathname}${window.location.search}${window.location.hash}`;
      window.location.replace(platformAccessHref(returnTo));
    }
  }, [path, session.state]);

  if (session.state === "unavailable") return <main className="platform-page"><div className="platform-main"><section className="platform-card"><h1>Platform unavailable</h1><p role="alert">Could not check your session. {session.message}</p><button onClick={refresh}>Try again</button></section></div></main>;
  if (session.state !== "signed-in") return <BootShell ownerSession={session} />;
  if (path === "/usage") return <Suspense fallback={<BootShell kind="usage" ownerSession={session} />}><UsagePage ownerSession={session} /></Suspense>;
  if (route.screen === "projects") return <Suspense fallback={<BootShell ownerSession={session} />}><ProjectListScreen ownerSession={session} /></Suspense>;
  if (route.screen === "editor") return <Suspense fallback={<BootShell kind="editor" ownerSession={session} />}><EditorApp key={`${session.ownerId}:${route.projectId}`} ownerSession={session} refreshOwnerSession={refresh} /></Suspense>;
  return <main className="platform-page"><div className="platform-main"><section className="platform-card"><h1>Page not found</h1><p>{route.path}</p><a href="/">Projects</a></section></div></main>;
}

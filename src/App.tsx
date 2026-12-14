import { lazy, Suspense, useEffect, useState } from "react";
import { BootShell } from "./components/BootShell";
import { platformAccessHref, useOwnerSession, type OwnerSession } from "./components/owner-session";
import { parseRoute, pushRoute } from "./lib/routing";
import { ProjectSources, type ProjectMetadata } from "./lib/project-sources";
import type { MiniAppProject } from "./lib/types";
import type { DeploymentReceipt } from "./deployments/client";

const ProjectListScreen = lazy(() => import("./components/ProjectListScreen").then((module) => ({ default: module.ProjectListScreen })));
const EditorApp = lazy(() => import("./EditorApp").then((module) => ({ default: module.EditorApp })));
const PlatformAccess = lazy(() => import("./components/PlatformAccess").then((module) => ({ default: module.PlatformAccess })));
const LocalFirstRun = lazy(() => import("./components/LocalFirstRun").then((module) => ({ default: module.LocalFirstRun })));
const UsagePage = lazy(() => import("./components/UsagePage").then((module) => ({ default: module.UsagePage })));
const DesignSystem = lazy(() => import("./components/DesignSystem").then((module) => ({ default: module.DesignSystem })));
const NotFound = lazy(() => import("./components/NotFound").then((module) => ({ default: module.NotFound })));

type LoadedWorkspace = { projects: MiniAppProject[]; missing: ProjectMetadata[]; deployments: Record<string, DeploymentReceipt> };

export function App() {
  const path = window.location.pathname;
  if (path === "/platform-access") return <Suspense fallback={<main className="platform-page" data-flavor="refugio" aria-busy="true" />}><PlatformAccess /></Suspense>;
  if (path === "/local") return <Suspense fallback={<main className="local-first-run" data-flavor="refugio" aria-busy="true">Opening local app…</main>}><LocalFirstRun /></Suspense>;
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

  if (session.state === "unavailable") return <main className="platform-page" data-flavor="refugio"><div className="platform-main"><section className="platform-card"><h1>Platform unavailable</h1><p role="alert">Could not check your session. {session.message}</p><button onClick={refresh}>Try again</button></section></div></main>;
  if (session.state !== "signed-in") return <BootShell ownerSession={session} />;
  if (path === "/usage") return <Suspense fallback={<BootShell kind="usage" ownerSession={session} />}><UsagePage key={session.ownerId} ownerSession={session} /></Suspense>;
  return <WorkspaceGate key={session.ownerId} ownerSession={session} refreshOwnerSession={refresh} route={route} />;
}

function WorkspaceGate({ ownerSession, refreshOwnerSession, route }: {
  ownerSession: Extract<OwnerSession, { state: "signed-in" }>;
  refreshOwnerSession: () => void;
  route: ReturnType<typeof parseRoute>;
}) {
  const [sources] = useState(() => new ProjectSources(ownerSession.ownerId));
  const [loaded, setLoaded] = useState<LoadedWorkspace | null>(null);
  const [error, setError] = useState("");
  const [editorOpened, setEditorOpened] = useState(route.screen === "editor");
  const [entry, setEntry] = useState<"preview" | "agent" | "code">("preview");
  const [notice, setNotice] = useState("");

  useEffect(() => {
    let active = true;
    void sources.load().then((value) => { if (active) setLoaded(value); }).catch((cause) => { if (active) setError(cause instanceof Error ? cause.message : String(cause)); });
    return () => { active = false; };
  }, [sources]);

  useEffect(() => { if (route.screen === "editor") setEditorOpened(true); }, [route]);

  if (error) return <main className="platform-page" data-flavor="refugio"><div className="platform-main"><section className="platform-card"><h1>Platform unavailable</h1><p role="alert">Could not load projects. {error}</p><button onClick={() => window.location.reload()}>Try again</button></section></div></main>;
  if (!loaded) return <BootShell kind={route.screen === "editor" ? "editor" : "projects"} ownerSession={ownerSession} />;
  if (route.screen === "not-found" && !editorOpened) return <Suspense fallback={<BootShell ownerSession={ownerSession} />}><NotFound what={route.what} path={route.path} /></Suspense>;

  const addProject = (project: MiniAppProject, nextEntry: "preview" | "agent" | "code") => {
    setLoaded((current) => current && ({ ...current, projects: [...current.projects.filter((item) => item.id !== project.id), project] }));
    setEntry(nextEntry);
    setNotice("");
  };
  const openProject = (projectId: string, nextEntry: "preview" | "agent" | "code") => {
    setEntry(nextEntry);
    pushRoute({ screen: "editor", projectId });
    window.dispatchEvent(new PopStateEvent("popstate"));
  };
  const removeProject = (projectId: string) => setLoaded((current) => current && ({
    ...current,
    projects: current.projects.filter((item) => item.id !== projectId),
    missing: current.missing.filter((item) => item.id !== projectId),
    deployments: Object.fromEntries(Object.entries(current.deployments).filter(([id]) => id !== projectId)) }));

  if (route.screen === "editor" || editorOpened) return <Suspense fallback={<BootShell kind="editor" ownerSession={ownerSession} />}><EditorApp ownerSession={ownerSession} refreshOwnerSession={refreshOwnerSession} sources={sources} loaded={loaded} initialEntry={entry} workspaceNotice={notice} onWorkspaceNotice={setNotice} /></Suspense>;
  return <Suspense fallback={<BootShell ownerSession={ownerSession} />}><ProjectListScreen key={ownerSession.ownerId} ownerSession={ownerSession} sources={sources} loaded={loaded} notice={notice} onNotice={setNotice} onOpenProject={openProject} onProjectCreated={addProject} onProjectDeleted={removeProject} /></Suspense>;
}

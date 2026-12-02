
export type PanelId = "explorer" | "code" | "data" | "files" | "auth" | "activity" | "preview" | "agent";

export type StackNode = { type: "stack"; panels: PanelId[]; active: number };
export type SplitNode = {
  type: "split";
  direction: "row" | "column";
  children: LayoutNode[];
  sizes: number[];
};
export type LayoutNode = StackNode | SplitNode;

export type LayoutState = {
  root: LayoutNode | null;
  closed: PanelId[];
  focused: PanelId | null;
  homes?: Partial<Record<PanelId, Home>>;
};

export type Side = "left" | "right" | "top" | "bottom";
export type DropZone = Side | "center";
export type Placement = {
  target: PanelId;
  zone: DropZone;
  before?: boolean;
};

export type Home = Placement & { size?: number };

export const panelIds: PanelId[] = ["explorer", "code", "data", "files", "auth", "activity", "preview", "agent"];

export const panelLabels: Record<PanelId, string> = {
  explorer: "File list",
  code: "Files",
  data: "Data",
  files: "Uploads",
  auth: "Access",
  activity: "What happened",
  preview: "Preview",
  agent: "Describe",
};

export const stagePanels: PanelId[] = ["preview", "agent", "code", "data", "auth", "files", "activity"];

export function stageLayout(active: PanelId, { rail, codeShare = 50 }: { rail: boolean; codeShare?: number }): LayoutState {
  const rest = stagePanels.filter((panel) => panel !== "code" && !(rail && panel === "agent"));
  const shown = active === "code" || !rest.includes(active) ? "preview" : active;
  const share = Math.min(Math.max(codeShare, 20), 80);
  return {
    root: split("row", [stack(["code"]), stack(rest, rest.indexOf(shown))], [share, round(100 - share)]),
    closed: rail ? ["explorer", "agent"] : ["explorer"],
    focused: active === "code" ? "code" : shown,
  };
}

export const editorPanels: PanelId[] = ["code", "data", "files", "auth", "activity"];

export const minShare = 8;

export function stack(panels: PanelId[], active = 0): StackNode {
  return { type: "stack", panels, active: clampIndex(active, panels.length) };
}

export function split(direction: "row" | "column", children: LayoutNode[], sizes?: number[]): SplitNode {
  return { type: "split", direction, children, sizes: sizes ?? evenSizes(children.length) };
}

function clampIndex(index: number, length: number): number {
  if (length === 0) return 0;
  return Math.max(0, Math.min(Math.round(index) || 0, length - 1));
}

function evenSizes(count: number): number[] {
  if (count <= 0) return [];
  const each = round(100 / count);
  const sizes = Array.from({ length: count }, () => each);
  sizes[count - 1] = round(100 - each * (count - 1));
  return sizes;
}

function round(value: number): number {
  return Math.round(value * 100) / 100;
}

export function defaultLayout(): LayoutState {
  return {
    root: split("row", [stack(["preview"]), stack(["agent"])], [64, 36]),
    closed: ["explorer", "code", "data", "files", "auth", "activity"],
    focused: "preview",
  };
}

export function panelsIn(node: LayoutNode | null): PanelId[] {
  if (!node) return [];
  return node.type === "stack" ? [...node.panels] : node.children.flatMap(panelsIn);
}

export function visiblePanels(node: LayoutNode | null): PanelId[] {
  if (!node) return [];
  if (node.type === "stack") {
    const panel = node.panels[node.active];
    return panel ? [panel] : [];
  }
  return node.children.flatMap(visiblePanels);
}

export function stackPathOf(node: LayoutNode | null, panel: PanelId, prefix: number[] = []): number[] | null {
  if (!node) return null;
  if (node.type === "stack") return node.panels.includes(panel) ? prefix : null;
  for (const [index, child] of node.children.entries()) {
    const found = stackPathOf(child, panel, [...prefix, index]);
    if (found) return found;
  }
  return null;
}

export function nodeAt(node: LayoutNode | null, path: number[]): LayoutNode | null {
  let current = node;
  for (const index of path) {
    if (!current || current.type !== "split") return null;
    current = current.children[index] ?? null;
  }
  return current;
}

function detach(node: LayoutNode | null, panel: PanelId): LayoutNode | null {
  if (!node) return null;
  if (node.type === "stack") {
    if (!node.panels.includes(panel)) return node;
    const panels = node.panels.filter((candidate) => candidate !== panel);
    if (panels.length === 0) return null;
    const removedIndex = node.panels.indexOf(panel);
    return stack(panels, removedIndex <= node.active ? node.active - 1 : node.active);
  }

  const kept: LayoutNode[] = [];
  const sizes: number[] = [];
  node.children.forEach((child, index) => {
    const next = detach(child, panel);
    if (!next) return;
    kept.push(next);
    sizes.push(node.sizes[index] ?? 0);
  });
  if (kept.length === 0) return null;
  if (kept.length === 1) return kept[0];
  const total = sizes.reduce((sum, size) => sum + size, 0) || 1;
  return split(node.direction, kept, sizes.map((size) => round((size / total) * 100)));
}

const sideAxis: Record<Side, "row" | "column"> = { left: "row", right: "row", top: "column", bottom: "column" };
const sideFirst: Record<Side, boolean> = { left: true, right: false, top: true, bottom: false };

function mapStack(node: LayoutNode, panel: PanelId, replace: (stack: StackNode) => LayoutNode): LayoutNode {
  if (node.type === "stack") return node.panels.includes(panel) ? replace(node) : node;
  return { ...node, children: node.children.map((child) => mapStack(child, panel, replace)) };
}

export function movePanel(state: LayoutState, panel: PanelId, placement: Placement): LayoutState {
  if (panel === placement.target) return state;
  const withoutPanel = detach(state.root, panel);
  const closed = state.closed.filter((id) => id !== panel);
  if (!withoutPanel) return { ...state, root: stack([panel]), closed, focused: panel };
  if (!panelsIn(withoutPanel).includes(placement.target)) return state;

  const root = mapStack(withoutPanel, placement.target, (group) => {
    if (placement.zone === "center") {
      const at = group.panels.indexOf(placement.target) + (placement.before ? 0 : 1);
      const panels = [...group.panels.slice(0, at), panel, ...group.panels.slice(at)];
      return stack(panels, at);
    }
    const moved = stack([panel]);
    const pair = sideFirst[placement.zone] ? [moved, group] : [group, moved];
    return split(sideAxis[placement.zone], pair);
  });

  return { ...state, root, closed, focused: panel };
}

export function openPanel(state: LayoutState, panel: PanelId): LayoutState {
  const path = stackPathOf(state.root, panel);
  if (path) {
    const group = nodeAt(state.root, path) as StackNode;
    return {
      ...state,
      root: writeNode(state.root!, path, stack(group.panels, group.panels.indexOf(panel))),
      focused: panel,
    };
  }

  const { [panel]: remembered, ...homes } = state.homes ?? {};
  const rest = { ...state, homes };
  for (const home of [remembered, defaultHomes[panel]]) {
    if (!home) continue;
    const restored = restoreAt(rest, panel, home);
    if (restored) return restored;
  }

  const host = hostPanelFor(rest);
  if (!host) return { ...rest, root: stack([panel]), closed: state.closed.filter((id) => id !== panel), focused: panel };
  return movePanel(rest, panel, { target: host, zone: "center" });
}

const defaultHomes: Partial<Record<PanelId, Home>> = {
  explorer: { target: "preview", zone: "left", size: 18 },
  code: { target: "preview", zone: "left", size: 32 },
  preview: { target: "agent", zone: "left", size: 64 },
  agent: { target: "preview", zone: "right", size: 36 },
};

function restoreAt(state: LayoutState, panel: PanelId, home: Home): LayoutState | null {
  if (home.target === panel) return null;
  const path = stackPathOf(state.root, home.target);
  if (!path || !state.root) return null;
  if (home.zone === "center") return movePanel(state, panel, home);

  const axis = sideAxis[home.zone];
  for (let depth = path.length - 1; depth >= 0; depth -= 1) {
    const parentPath = path.slice(0, depth);
    const parent = nodeAt(state.root, parentPath);
    if (!parent || parent.type !== "split" || parent.direction !== axis) continue;
    const at = path[depth] + (sideFirst[home.zone] ? 0 : 1);
    const count = parent.children.length + 1;
    const share = Math.min(Math.max(home.size ?? 100 / count, minShare), 100 - minShare * parent.children.length);
    const sizes = parent.sizes.map((size) => size * ((100 - share) / 100));
    const children = [...parent.children.slice(0, at), stack([panel]), ...parent.children.slice(at)];
    sizes.splice(at, 0, share);
    return {
      ...state,
      root: writeNode(state.root, parentPath, split(axis, children, shareOut(sizes))),
      closed: state.closed.filter((id) => id !== panel),
      focused: panel,
    };
  }
  return movePanel(state, panel, home);
}

function homeOf(root: LayoutNode | null, panel: PanelId): Home | null {
  const path = stackPathOf(root, panel);
  const group = path ? nodeAt(root, path) : null;
  if (!path || !group || group.type !== "stack") return null;
  if (group.panels.length > 1) {
    const index = group.panels.indexOf(panel);
    const neighbour = group.panels[index + 1] ?? group.panels[index - 1];
    return { target: neighbour, zone: "center", before: group.panels.indexOf(neighbour) > index };
  }
  if (path.length === 0) return null;
  const parent = nodeAt(root, path.slice(0, -1));
  if (!parent || parent.type !== "split") return null;
  const index = path[path.length - 1];
  const after = parent.children[index + 1];
  const before = parent.children[index - 1];
  const size = parent.sizes[index];
  if (after) {
    return { target: panelsIn(after)[0], zone: parent.direction === "row" ? "left" : "top", size };
  }
  if (before) {
    return { target: panelsIn(before).at(-1)!, zone: parent.direction === "row" ? "right" : "bottom", size };
  }
  return null;
}

function hostPanelFor(state: LayoutState): PanelId | null {
  const open = panelsIn(state.root);
  if (open.length === 0) return null;
  const preferred = [state.focused, ...editorPanels].find(
    (candidate) => candidate && open.includes(candidate),
  );
  return (preferred as PanelId | undefined) ?? open[0];
}

export function closePanel(state: LayoutState, panel: PanelId): LayoutState {
  if (!panelsIn(state.root).includes(panel)) return state;
  const home = homeOf(state.root, panel);
  const root = detach(state.root, panel);
  const focused = state.focused === panel ? visiblePanels(root)[0] ?? null : state.focused;
  const { [panel]: _previous, ...homes } = state.homes ?? {};
  return {
    root,
    closed: [...state.closed.filter((id) => id !== panel), panel],
    focused,
    homes: home ? { ...homes, [panel]: home } : homes,
  };
}

export function resetLayout(): LayoutState {
  return defaultLayout();
}

export function togglePanel(state: LayoutState, panel: PanelId): LayoutState {
  return visiblePanels(state.root).includes(panel) ? closePanel(state, panel) : openPanel(state, panel);
}

export function isOpen(state: LayoutState, panel: PanelId): boolean {
  return panelsIn(state.root).includes(panel);
}

export function isVisible(state: LayoutState, panel: PanelId): boolean {
  return visiblePanels(state.root).includes(panel);
}

export function activateTab(state: LayoutState, path: number[], index: number): LayoutState {
  const group = nodeAt(state.root, path);
  if (!state.root || !group || group.type !== "stack") return state;
  const next = stack(group.panels, index);
  return { ...state, root: writeNode(state.root, path, next), focused: next.panels[next.active] ?? state.focused };
}

export function resizeSplit(state: LayoutState, path: number[], index: number, share: number): LayoutState {
  const node = nodeAt(state.root, path);
  if (!state.root || !node || node.type !== "split") return state;
  if (!Number.isFinite(share) || index < 0 || index + 1 >= node.children.length) return state;

  const pair = (node.sizes[index] ?? 0) + (node.sizes[index + 1] ?? 0);
  if (!(pair > 0)) return state;
  const floor = Math.min(minShare, 100 / node.children.length);
  const lowest = Math.min(floor / pair, 0.5);
  const clamped = Math.min(Math.max(share, lowest), 1 - lowest);

  const sizes = [...node.sizes];
  sizes[index] = round(clamped * pair);
  sizes[index + 1] = round(pair - sizes[index]);
  return setSizes(state, path, sizes);
}

export function setSizes(state: LayoutState, path: number[], sizes: number[]): LayoutState {
  const node = nodeAt(state.root, path);
  if (!state.root || !node || node.type !== "split" || node.children.length !== sizes.length) return state;
  return { ...state, root: writeNode(state.root, path, { ...node, sizes: shareOut(sizes) }) };
}

function shareOut(sizes: number[]): number[] {
  if (sizes.length === 0) return [];
  const floor = Math.min(minShare, 100 / sizes.length);
  const total = sizes.reduce((sum, size) => sum + Math.max(0, size), 0) || 1;
  const scaled = sizes.map((size) => (Math.max(0, size) / total) * 100);

  const deficit = scaled.reduce((sum, size) => sum + Math.max(0, floor - size), 0);
  const spare = scaled.reduce((sum, size) => sum + Math.max(0, size - floor), 0) || 1;
  const settled = scaled.map((size) =>
    size < floor ? floor : size - ((size - floor) / spare) * deficit,
  );

  const rounded = settled.map(round);
  rounded[rounded.length - 1] = round(100 - rounded.slice(0, -1).reduce((sum, size) => sum + size, 0));
  return rounded;
}

function writeNode(root: LayoutNode, path: number[], node: LayoutNode): LayoutNode {
  if (path.length === 0) return node;
  if (root.type !== "split") return root;
  const [index, ...rest] = path;
  return {
    ...root,
    children: root.children.map((child, at) => (at === index ? writeNode(child, rest, node) : child)),
  };
}

const renamed: Record<string, PanelId> = { workbench: "code", database: "data" };

export function normalizeLayout(value: unknown): LayoutState {
  if (!value || typeof value !== "object") return defaultLayout();
  const input = value as Record<string, unknown>;
  const seen = new Set<PanelId>();

  const readPanel = (raw: unknown): PanelId | null => {
    const name = typeof raw === "string" ? (renamed[raw] ?? raw) : "";
    const panel = name as PanelId;
    if (!panelIds.includes(panel) || seen.has(panel)) return null;
    seen.add(panel);
    return panel;
  };

  const clean = (node: unknown): LayoutNode | null => {
    if (!node || typeof node !== "object") return null;
    const candidate = node as Record<string, unknown>;

    if (candidate.type === "leaf") {
      const panel = readPanel(candidate.panel);
      return panel ? stack([panel]) : null;
    }
    if (candidate.type === "stack") {
      const panels = Array.isArray(candidate.panels)
        ? candidate.panels.map(readPanel).filter((panel): panel is PanelId => Boolean(panel))
        : [];
      return panels.length > 0 ? stack(panels, Number(candidate.active) || 0) : null;
    }
    if (candidate.type !== "split" || !Array.isArray(candidate.children)) return null;
    const stored = candidate.children;

    const children: LayoutNode[] = [];
    const sizes: number[] = [];
    stored.forEach((child, index) => {
      const next = clean(child);
      if (!next) return;
      children.push(next);
      const size = Number((candidate.sizes as number[] | undefined)?.[index]);
      sizes.push(Number.isFinite(size) && size > 0 ? size : 100 / stored.length);
    });
    if (children.length === 0) return null;
    if (children.length === 1) return children[0];
    const total = sizes.reduce((sum, size) => sum + size, 0) || 1;
    const direction = candidate.direction === "column" ? "column" : "row";
    return split(direction, children, sizes.map((size) => round((size / total) * 100)));
  };

  const root = clean(input.root);
  if (!root) return defaultLayout();

  const storedClosed = Array.isArray(input.closed) ? input.closed : Array.isArray(input.hidden) ? input.hidden : [];
  const closed = storedClosed
    .map((raw) => (typeof raw === "string" ? (renamed[raw] ?? raw) : "") as PanelId)
    .filter((panel) => panelIds.includes(panel) && !seen.has(panel));
  for (const panel of closed) seen.add(panel);
  for (const panel of panelIds) if (!seen.has(panel)) closed.push(panel);

  const focusedRaw = typeof input.focused === "string" ? (renamed[input.focused] ?? input.focused) : "";
  const focused = panelsIn(root).includes(focusedRaw as PanelId)
    ? (focusedRaw as PanelId)
    : visiblePanels(root)[0] ?? null;

  const homes: Partial<Record<PanelId, Home>> = {};
  const storedHomes = input.homes && typeof input.homes === "object" ? input.homes as Record<string, unknown> : {};
  for (const [key, raw] of Object.entries(storedHomes)) {
    const home = readHome(raw);
    if (panelIds.includes(key as PanelId) && home && home.target !== key) homes[key as PanelId] = home;
  }

  return { root, closed: [...new Set(closed)], focused, homes };
}

const zones: DropZone[] = ["left", "right", "top", "bottom", "center"];

function readHome(raw: unknown): Home | null {
  if (!raw || typeof raw !== "object") return null;
  const value = raw as Record<string, unknown>;
  if (!panelIds.includes(value.target as PanelId) || !zones.includes(value.zone as DropZone)) return null;
  const size = Number(value.size);
  return {
    target: value.target as PanelId,
    zone: value.zone as DropZone,
    ...(typeof value.before === "boolean" ? { before: value.before } : {}),
    ...(Number.isFinite(size) && size > 0 && size < 100 ? { size } : {}),
  };
}

const storageKey = "konae:layout-v2";

export function loadLayout(storage?: Pick<Storage, "getItem">): LayoutState {
  try {
    const raw = (storage === undefined ? localStorage : storage).getItem(storageKey);
    return raw ? normalizeLayout(JSON.parse(raw)) : defaultLayout();
  } catch {
    return defaultLayout();
  }
}

export function saveLayout(state: LayoutState, storage?: Pick<Storage, "setItem">): void {
  try {
    (storage === undefined ? localStorage : storage).setItem(storageKey, JSON.stringify(state));
  } catch {
    return;
  }
}

export function dropZoneAt(
  box: { left: number; top: number; width: number; height: number },
  x: number,
  y: number,
): DropZone {
  const fromLeft = (x - box.left) / box.width;
  const fromTop = (y - box.top) / box.height;
  const edges: Array<[Side, number]> = [
    ["left", fromLeft],
    ["right", 1 - fromLeft],
    ["top", fromTop],
    ["bottom", 1 - fromTop],
  ];
  const [side, distance] = edges.reduce((closest, entry) => (entry[1] < closest[1] ? entry : closest));
  return distance < 0.25 ? side : "center";
}

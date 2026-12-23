import { parse } from "@babel/parser";

type Node = { type: string; [key: string]: unknown };
export type ModuleRequests = {
  /** Has import, export or import.meta, so top-level `this` is undefined. */
  esm: boolean;
  /** Declares its own top-level require. */
  localRequire: boolean;
  /** Calls import() or the module's own require() with a name known only at run time. */
  computed: boolean;
  /** Names requested inside a try block, where the code handles a missing module. */
  guarded: Set<string>;
};

const isNode = (value: unknown): value is Node => !!value && typeof value === "object" && typeof (value as Node).type === "string";
const isFunction = (node: Node) => /^(?:Function|ArrowFunction)|^(?:Object|Class(?:Private)?)Method$/.test(node.type);
const children = (node: Node) => Object.values(node).flat().filter(isNode);

function bindsRequire(pattern: unknown): boolean {
  return isNode(pattern) && (pattern.type === "Identifier" ? pattern.name === "require" : children(pattern).some(bindsRequire));
}

function declaresRequire(scope: Node): boolean {
  const pending = isFunction(scope) ? children({ type: "", body: scope.body }) : children(scope);
  if (isFunction(scope) && (scope.params as unknown[]).some(bindsRequire)) return true;
  while (pending.length) {
    const node = pending.pop()!;
    if (/^(?:VariableDeclarator|FunctionDeclaration|ImportSpecifier|ImportDefaultSpecifier)$/.test(node.type)
      && bindsRequire(node.id ?? node.local)) return true;
    if (!isFunction(node)) pending.push(...children(node));
  }
  return false;
}

function literal(node: unknown): string | undefined {
  if (!isNode(node)) return undefined;
  if (node.type === "StringLiteral") return node.value as string;
  if (node.type !== "TemplateLiteral" || (node.expressions as unknown[]).length) return undefined;
  return ((node.quasis as { value: { cooked: string } }[])[0]).value.cooked;
}

/** Returns undefined when the file does not parse. The bundler reports that error with its location. */
export function moduleRequests(source: string): ModuleRequests | undefined {
  let program: Node;
  try {
    program = parse(source, { sourceType: "unambiguous", plugins: ["typescript", "jsx"], createImportExpressions: true }).program as unknown as Node;
  } catch { return undefined; }
  const localRequire = declaresRequire(program);
  const requests: ModuleRequests = { esm: program.sourceType === "module", localRequire, computed: false, guarded: new Set() };
  const pending = [{ node: program, local: localRequire, inTry: false }];
  while (pending.length) {
    const { node, local, inTry } = pending.pop()!;
    const callee = node.callee;
    const required = node.type === "CallExpression" && !local && isNode(callee) && callee.type === "Identifier" && callee.name === "require";
    if (required || node.type === "ImportExpression") {
      const name = literal(required ? (node.arguments as unknown[])[0] : node.source);
      if (name === undefined) requests.computed = true;
      else if (inTry) requests.guarded.add(name);
    }
    for (const child of children(node)) pending.push({
      node: child,
      local: local || isFunction(child) && declaresRequire(child),
      inTry: node.type === "TryStatement" ? inTry || child === node.block : inTry && !isFunction(child),
    });
  }
  return requests;
}

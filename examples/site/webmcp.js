export function registerSiteTools(window, links, lang) {
  const manager = window.toolManager?.registerTool ? window.toolManager : window.document.modelContext;
  if (!manager?.registerTool) return;

  const string = { type: "string" };
  const object = (properties) => ({
    type: "object", properties, required: Object.keys(properties), additionalProperties: false,
  });
  const tools = [
    {
      name: "search_konae_docs",
      title: "Search Konae docs",
      description: "Search the public Konae documentation and return up to 12 matching sections.",
      inputSchema: object({ query: { type: "string", minLength: 1, maxLength: 100 } }),
      outputSchema: object({ matches: { type: "array", items: object({ title: string, snippet: string, url: string }) } }),
      async execute({ query }) {
        const q = query.trim();
        if (!q || q.length > 100) throw Error("Enter a search term of 1 to 100 characters.");
        const rows = await window.miniapp.actions.call("docs.search", { q });
        return { matches: rows.map(({ title, snippet, path }) => ({
          title, snippet, url: new URL(path.replace(/^index(?=#|$)/, ""), links.docs).href,
        })) };
      },
    },
    {
      name: "konae_get_started",
      title: "Get started with Konae",
      description: "Get links to the invitation form, editor, first app guide and local CLI instructions.",
      inputSchema: object({}),
      outputSchema: object({ invitation: string, editor: string, guide: string, cli: string }),
      async execute() {
        return { invitation: `${links.invite}?lang=${lang}`, editor: links.editor, guide: links["first-app"], cli: links.cli };
      },
    },
  ];

  function register() {
    const controller = new AbortController();
    window.addEventListener("pagehide", () => controller.abort(), { once: true });
    for (const { name, execute, outputSchema, ...info } of tools) {
      const properties = { ...info, annotations: { readOnlyHint: true } };
      const tool = manager === window.toolManager
        ? { name, naturalLanguageProperties: { ...properties, outputSchema }, execute }
        : { name, ...properties, async execute(input) {
            return { content: [{ type: "text", text: JSON.stringify(await execute(input)) }] };
          } };
      Promise.resolve().then(() => manager.registerTool(tool, { signal: controller.signal }))
        .catch((error) => { if (!controller.signal.aborted) console.warn(name, error); });
    }
  }
  register();
  window.addEventListener("pageshow", (event) => { if (event.persisted) register(); });
}

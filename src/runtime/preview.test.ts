import { describe, expect, test } from "bun:test";
import { cloneStarter } from "../lib/starter";
import { createHostedArtifact } from "./artifact";
import { createPreviewDocument } from "./preview";
import { encodeBase64 } from "../mcp/client";

const project = { ...cloneStarter(), modules: { actions: { on: true }, auth: { on: true } } };

function sdkSurfaceOf(html: string): string[] {
  const source = html.match(/<script data-konae-runtime>([\s\S]*?)<\/script>/)?.[1];
  if (!source) throw new Error("no bootstrap script in the document");

  const host: Record<string, any> = {};
  const scope: Record<string, unknown> = {
    window: host,
    addEventListener: () => {},
    location: { pathname: "/" },
    parent: { postMessage: () => {} },
    fetch: async () => ({ ok: true, json: async () => ({}) }),
    document: { createElement: () => ({ style: {}, dataset: {} }), body: { appendChild: () => {} } }, FormData: class {}, FileReader: class {} };
  new Function(...Object.keys(scope), source)(...Object.values(scope));

  return Object.entries(host.miniapp as Record<string, Record<string, unknown>>)
    .flatMap(([group, members]) => Object.keys(members).map((member) => `${group}.${member}`))
    .sort();
}

describe("preview document", () => {
  test("a static project preview has no SDK runtime", () => {
    const document = createPreviewDocument({ ...project, files: { "index.html": "<!doctype html><title>Static</title>" }, manifest: { ...project.manifest, visibility: "public" }, modules: { actions: { on: false }, auth: { on: false }, files: { on: false }, seo: { on: true } } });
    expect(document).not.toContain("data-konae-runtime");
    expect(document).not.toContain("window.miniapp");
    expect(document).toContain("addEventListener('error'");
    expect(document).toContain("preview_error");
  });
  test("runs app.js as a module, the same way a Deployment does", () => {
    const document = createPreviewDocument(project);
    expect(document).toContain('<script type="module">');
    expect(document).not.toContain("AsyncFunction");
    expect(document).toContain(project.files["app.js"].trim().split("\n")[0]);
  });

  test("reports runtime failures instead of failing silently", () => {
    const document = createPreviewDocument(project);
    expect(document).toContain("addEventListener('error'");
    expect(document).toContain("addEventListener('unhandledrejection'");
    expect(document).toContain("preview.error");
  });

  test("offers a Capsule exactly the SDK a Deployment offers", () => {
    const preview = sdkSurfaceOf(createPreviewDocument(project));
    expect(preview).toEqual(sdkSurfaceOf(createHostedArtifact({ body: "", styles: "", script: "" }).files["index.html"]));
    expect(preview).toEqual(["actions.call", "auth.completeLink", "auth.continueToApp", "auth.managePasskeys", "auth.options", "auth.readLink", "auth.requestPasswordReset", "auth.session", "auth.signIn", "auth.signInWithGoogle", "auth.signInWithPasskey", "auth.signInWithPassword", "auth.signOut", "auth.signUp", "auth.signUpWithPasskey", "files.delete", "files.list", "files.update", "files.upload", "files.url", "functions.call", "page.params", "page.url"]);
  });

  test("keeps a closing script tag inside app.js from ending the script element", () => {
    const hostile = { ...project, files: { ...project.files, "app.js": "const html = '</script><img onerror=alert(1)>';" } };
    expect(createPreviewDocument(hostile)).not.toContain("</script><img");
  });

  test("inlines public asset bytes at shared served paths and leaves unrelated text alone", () => {
    const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x00, 0xff]);
    const data = `data:image/png;base64,${encodeBase64(png)}`;
    const source = {
      ...project,
      files: {
        ...project.files,
        "index.html": '<img src="/images/a%20mark.png?v=1#logo"><img srcset="images/a%20mark.png 1x, https://cdn.example/a.png 2x"><img srcset="data:image/png;base64,AAAA 1x, /images/a%20mark.png 2x"><link rel="icon" href="/images/a%20mark.png"><p>/images/a%20mark.png</p><script>const text="/images/a%20mark.png"</script>',
        "styles.css": '.hero{background-image:url("images/a%20mark.png?theme=dark#x")}.external{background:url(https://cdn.example/bg.png)}',
        "public/images/a mark.png": encodeBase64(png) }, encodings: { "public/images/a mark.png": "base64" } };
    const document = createPreviewDocument(source);
    expect(document.split(data).length - 1).toBe(5);
    expect(document).toContain(`srcset="data:image/png;base64,AAAA 1x, ${data} 2x"`);
    expect(document).toContain('<p>/images/a%20mark.png</p>');
    expect(document).toContain('const text="/images/a%20mark.png"');
    expect(document).toContain("https://cdn.example/bg.png");
  });

  test("uses the public prefix rule for normalized relative asset URLs", () => {
    const png = new Uint8Array([1, 2, 3]);
    const data = `data:image/png;base64,${encodeBase64(png)}`;
    const source = {
      ...project,
      files: { ...project.files, "index.html": '<img src="./public/../images/a.png?x#y">', "public/images/a.png": encodeBase64(png) },
      encodings: { "public/images/a.png": "base64" } };
    expect(createPreviewDocument(source)).toContain(`src="${data}#y"`);
  });

  test("inlines a linked public stylesheet and resolves its relative image", () => {
    const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2]);
    const data = `data:image/png;base64,${encodeBase64(png)}`;
    const source = {
      ...project,
      files: {
        ...project.files,
        "index.html": '<link rel="stylesheet" href="/theme.css"><div class="hero"></div>',
        "public/theme.css": '.hero { color: rgb(16, 32, 48); background: url("./logo.png?q=1#hero"); }',
        "public/logo.png": encodeBase64(png) }, encodings: { "public/logo.png": "base64" } };
    const document = createPreviewDocument(source);
    expect(document).toContain("<style>.hero { color: rgb(16, 32, 48); background: url(");
    expect(document).toContain(`url("${data}#hero")`);
    expect(document).not.toContain('href="/theme.css"');
  });

  test("keeps a stylesheet link when the file contains invalid UTF-8", () => {
    const source = {
      ...project,
      files: { ...project.files, "index.html": '<link rel="stylesheet" href="/binary.css"><img src="/binary.css">', "public/binary.css": "/w==" },
      encodings: { "public/binary.css": "base64" } };
    const document = createPreviewDocument(source);
    expect(document).toContain('<link rel="stylesheet" href="/binary.css">');
    expect(document).toContain('<img src="data:application/octet-stream;base64,/w==">');
  });

  test("preserves linked stylesheet media and disables a stylesheet that started disabled", () => {
    const source = {
      ...project,
      files: {
        ...project.files,
        "index.html": '<link rel="stylesheet" href="/print.css" media="print"><link rel="stylesheet" href="/disabled.css" media="screen" disabled><p class="print-only">Print</p>',
        "public/print.css": ".print-only{color:rgb(16,32,48)}", "public/disabled.css": ".print-only{background-color:rgb(16,32,48)}" } };
    const document = createPreviewDocument(source);
    expect(document).toContain('<style media="print">.print-only{color:rgb(16,32,48)}</style>');
    expect(document).toContain('<style media="not all" data-konae-media="screen">.print-only{background-color:rgb(16,32,48)}</style><script>var style=document.currentScript.previousElementSibling;style.media=style.dataset.konaeMedia;style.disabled=true</script>');
  });

  test("keeps SVG fragments on HTML and CSS data URLs without changing their payload", () => {
    const svg = '<svg xmlns="http://www.w3.org/2000/svg"><view id="focus" viewBox="0 0 4 4"/></svg>';
    const data = `data:image/svg+xml;base64,${encodeBase64(new TextEncoder().encode(svg))}`;
    const source = {
      ...project,
      files: {
        ...project.files,
        "index.html": '<img src="/views.svg?version=1#focus"><div class="svg-background"></div>',
        "styles.css": '.svg-background{background-image:url("/views.svg?version=1#focus")}', "public/views.svg": svg } };
    const document = createPreviewDocument(source);
    expect(document).toContain(`src="${data}#focus"`);
    expect(document).toContain(`url("${data}#focus")`);
  });

  test("preserves data-prefixed attributes on image elements", () => {
    const png = new Uint8Array([1, 2, 3]);
    const source = {
      ...project,
      files: { ...project.files, "index.html": '<img data-src="/logo.png" data-style="background:url(/logo.png)" src="https://example.test/logo.png">', "public/logo.png": encodeBase64(png) },
      encodings: { "public/logo.png": "base64" } };
    const document = createPreviewDocument(source);
    expect(document).toContain('data-src="/logo.png"');
    expect(document).toContain('data-style="background:url(/logo.png)"');
    expect(document).toContain('src="https://example.test/logo.png"');
  });

  test("emits the compiled module exactly as a Deployment does", () => {
    const script = "miniapp.actions.call('hello.read');\nconst x = 1;\nif (!document.querySelector('#app')) throw new Error('boom');\nexport { x };";
    const body = "<main id=app></main>";
    const styles = "main { color: red }";
    const preview = createPreviewDocument({ ...project, files: { ...project.files, "index.html": body, "styles.css": styles, "app.js": script } });
    const deployed = createHostedArtifact({ body, styles, script }).files["index.html"];

    const moduleOf = (html: string) => html.match(/<script type="module">([\s\S]*?)<\/script>/)?.[1];
    expect(moduleOf(preview)).toBe(script);
    expect(moduleOf(deployed)).toBe(script);
    expect(() => new Bun.Transpiler({ loader: "js" }).transformSync(moduleOf(preview)!)).not.toThrow();
    const withoutRuntime = (html: string) => html.replace(/<script data-konae-runtime>[\s\S]*?<\/script>/, "");
    expect(withoutRuntime(preview)).toBe(withoutRuntime(deployed));
  });
});

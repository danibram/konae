import { cp, rm } from "node:fs/promises";
import { dirname, resolve } from "node:path";

const outdir = "out/editor-bun";
await rm(outdir, { recursive: true, force: true });
await cp("public", outdir, { recursive: true });

const build = await Bun.build({
  entrypoints: ["./index.html"],
  outdir,
  target: "browser",
  minify: true,
  splitting: true,
  publicPath: "/",
  external: ["/refugio/*"],
  naming: { chunk: "assets/[name]-[hash].[ext]", asset: "assets/[name]-[hash].[ext]" },
  define: {
    "import.meta.env.DEV": "false",
    "import.meta.env.VITE_KONAE_DURABLE_STAGING": JSON.stringify(process.env.VITE_KONAE_DURABLE_STAGING ?? "false"),
  },
  plugins: [{
    name: "editor-assets",
    setup(builder) {
      builder.onLoad({ filter: /index\.html$/ }, async ({ path }) => ({
        contents: (await Bun.file(path).text()).replace('href="/favicon.svg"', 'href="./public/favicon.svg"'),
        loader: "html",
      }));

      // Let the browser fetch only the font subsets it needs.
      builder.onResolve({ filter: /^\.\/.*\.woff2$/ }, async ({ path, importer }) => {
        const bytes = await Bun.file(resolve(dirname(importer), path)).bytes();
        const url = `/assets/${Bun.hash(bytes).toString(16)}.woff2`;
        await Bun.write(outdir + url, bytes);
        return { path: url, external: true };
      });

      builder.onResolve({ filter: /\?(raw|url)$/ }, ({ path, importer }) => {
        const [request, namespace] = path.split("?");
        return { path: Bun.resolveSync(request, dirname(importer)), namespace };
      });
      for (const namespace of ["raw", "url"]) {
        builder.onLoad({ filter: /.*/, namespace }, async ({ path }) => ({
          contents: await Bun.file(path).bytes(),
          loader: namespace === "raw" ? "text" : "file",
        }));
      }
    },
  }],
});

for (const log of build.logs) console.warn(log);
console.log(`Built the editor in ${outdir}`);

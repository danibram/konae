# Konae home concepts

Open [Konae.html](Konae.html) locally. Switch between Irati, Herbario and Marea with the bottom controls. The Logo menu changes the header, footer, folder illustration and browser icon together. The language link keeps the selected theme and symbol. The demo uses local state. Invitation, documentation and account links lead to the live site.

Run `node spikes/home-nature/build.mjs` from the repository root to regenerate the comparison from the two home pages, styles and demo in `examples/site`. The PNGs are design mockups of the first screen, independent of the HTML build.

Pass a fresh output directory to write standalone variant builds for HTTP testing. Each directory contains the English and Spanish home pages with a shared CSS file, JS module and deferred SQL checker. Other pages and the deployment configuration remain in the original app.

The size report sums gzip bytes for each Spanish HTML, local stylesheet and initial script dependency. It excludes remote fonts, favicons, HTTP headers and the deferred SQL module in the variants. The comparison file bundles all styles, both languages, all drawings and the SQL module so it can run offline.

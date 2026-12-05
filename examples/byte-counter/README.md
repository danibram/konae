# Contador de bytes

Open the app and measure `piñón`. The HTTP Function returns seven UTF-8 bytes. The device total shows only deliveries accepted by File intake.

Before running locally, follow [Add a function](../../docs/functions.md#add-a-function) to configure the runner and preparer. Export their absolute paths and an absolute `KONAE_FUNCTIONS_WASM_CACHE` path. On macOS, also export `KONAE_FUNCTIONS_DEVELOPMENT=1`. Keep that shell environment for both `dev` and `test`.

For a local delivery, run `konae dev --dir examples/byte-counter` once and stop it. Write the test file with `printf abc > /tmp/meter.txt`. Run `konae test --dir examples/byte-counter intake fixture --path meter.txt --file /tmp/meter.txt --delivery-key meter-1` twice, then start dev again. Reload the page. A fresh app shows one delivery and three bytes. In production, upload the same file to the FTPS device destination `meter` with its issued credential. [FTPS setup](../../docs/ftps.md)

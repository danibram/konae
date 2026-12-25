import { buildLocal, exportLocal as exportWith, publishLocal as publishWith } from "./konae";

// These tests check the release steps, not the bundler. guest-build-cli.test.ts runs the guest build that the commands use.
export const publishLocal = (...[root, config, token, warn, confirm, planOnly]: Parameters<typeof publishWith>) =>
  publishWith(root, config, token, warn, confirm, planOnly, undefined, buildLocal);

export const exportLocal = (...[root, output, remote]: Parameters<typeof exportWith>) => exportWith(root, output, remote, buildLocal);

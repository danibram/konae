# Releasing

A release is a git tag `vX.Y.Z` that matches the versions in `package.json`, the Cargo workspace and `CHANGELOG.md`. Pushing it publishes binaries and images.

Pushing the tag builds the `kernel` and compiled `konae` CLI binaries and the install images, and opens a GitHub Release from the matching `## [X.Y.Z]` section. This page is for people who release Konae itself. An installation that only runs a release starts at [Use a published image](#use-a-published-image).

## Before you start

- Check open pull requests and pending local work. Integrate every finished branch in the release scope into `main`.
- Review the diff from the last release tag.
- Run the editor build and the checks that exercise the changed Kernel and editor paths.

### Checks on a release pull request

Functions and Installation recovery skip their builds and tests when the PR only updates the matching versions in `package.json`, `kernel-rs/Cargo.toml` and `kernel-rs/Cargo.lock`, with an optional changelog entry. A dependency, feature or source change rules out this shortcut. The tag still builds and checks the images.

On PRs that exercise Functions, each Linux architecture runs three sessions per engine. Start the Functions runner workflow manually for five sessions. Both use 40 samples per warm case and the same latency limits.

## Cut a release

1. **Pick the version.** Choose the next SemVer from the Unreleased bullets: major for a breaking change, minor for a feature, patch for a fix.
2. **Move the Changelog bullets.** Move the Unreleased bullets into a new section, and leave an empty `## [Unreleased]` above it.

   ```md
   ## [X.Y.Z] - YYYY-MM-DD

   ### Added
   - ...
   ```

3. **Set both versions.** Set `package.json` `version` and `kernel-rs/Cargo.toml` `[workspace.package] version` to `X.Y.Z`. Refresh the Cargo workspace entries in `kernel-rs/Cargo.lock` with `cargo update --workspace --manifest-path kernel-rs/Cargo.toml`.
4. **Commit on `main`.**

   ```sh
   git add CHANGELOG.md package.json kernel-rs/Cargo.toml kernel-rs/Cargo.lock
   git commit -m "chore: release vX.Y.Z"
   ```

5. **Tag and push.**

   ```sh
   git tag -a "vX.Y.Z" -m "vX.Y.Z"
   git push origin main "vX.Y.Z"
   ```

6. **Let the workflow publish.** The [Release](../.github/workflows/release.yml) workflow checks that the tag matches both version fields and that `CHANGELOG.md` has a `## [X.Y.Z]` section. It builds the eight configured binaries and both images, and pushes the images to GHCR. Then it creates the GitHub Release from that section, with the binaries and `SHA256SUMS` attached.

## Check it worked

Watch the Release workflow to the end. Then check that the tag has been published, that the GitHub Release body matches the changelog section, and that each named asset in [Release files](#release-files) exists. Do this before you share a download link. A configured workflow is not evidence of a published release.

If GitHub cancels a macOS job before assigning a runner, check whether `merge` already published both image tags. Rerun the cancelled binary job from the Actions page. The GitHub Release waits for all eight binaries. Reuse the same tag and commit.

After the first release, set each package's visibility to Public under the repository's Packages settings. Otherwise GHCR keeps them private to the account.

## Track changes

1. **Type each commit.** Write commits with a [Conventional Commits](https://www.conventionalcommits.org/) type in the subject: `feat:`, `fix:`, `docs:`, `chore:`, `refactor:`, `test:`, `perf:`. The type decides which Changelog heading the change belongs under. A breaking change adds `!` after the type or a `BREAKING CHANGE:` footer, and forces a major bump.
2. **Add a Changelog bullet.** When the change is worth naming in a release, add a bullet under `## [Unreleased]` in `CHANGELOG.md` in the same pull request. Group under `Added`, `Changed`, `Fixed`, `Deprecated`, `Removed` or `Security`. Skip noise that only the commit history needs.
3. **Leave the versions alone.** Keep `package.json` `version` and `kernel-rs/Cargo.toml` `[workspace.package] version` equal. Bump them only when you cut a release.

## What a release publishes

| Image | Dockerfile | Pull |
| --- | --- | --- |
| Konae (Kernel + owners, MCP, project list, built editor) | `Dockerfile.konae` | `ghcr.io/danibram/konae:X.Y.Z` |
| Kernel alone (exported app folders) | `Dockerfile.kernel` | `ghcr.io/danibram/konae-kernel:X.Y.Z` |

Each push also tags `X.Y` and `latest`. Both images are multi-arch. One tag holds a `linux/amd64` and a `linux/arm64` image, and Docker pulls the one that matches the machine. The editor image in `Dockerfile` stays local to Compose and is not published.

### Release files

A published GitHub Release carries the `kernel` binary and the compiled `konae` CLI for each of four configured platforms, plus a checksum file. The workflow configures eight binaries and writes all eight checksums.

| File | Platform |
| --- | --- |
| `kernel-X.Y.Z-darwin-arm64` | macOS on Apple Silicon |
| `kernel-X.Y.Z-darwin-x64` | macOS on Intel |
| `kernel-X.Y.Z-linux-x64` | Linux on x86-64 |
| `kernel-X.Y.Z-linux-arm64` | Linux on arm64 |
| `konae-X.Y.Z-darwin-arm64` | Compiled Konae CLI on macOS Apple Silicon |
| `konae-X.Y.Z-darwin-x64` | Compiled Konae CLI on macOS Intel |
| `konae-X.Y.Z-linux-x64` | Compiled Konae CLI on Linux x86-64 |
| `konae-X.Y.Z-linux-arm64` | Compiled Konae CLI on Linux arm64 |
| `SHA256SUMS` | The SHA-256 of all eight binaries, one `<hash>  <file>` line each |

The release workflow builds Linux binaries in `rust:1.91-bookworm` and macOS binaries on `macos-15` runners. Do not infer minimum operating-system support from those build settings. Inspect and test each published artifact before you state its requirements.

To check a download, go to the folder that holds the file. On Linux, run `sha256sum -c --ignore-missing SHA256SUMS`. On macOS, run `shasum -a 256 -c --ignore-missing SHA256SUMS`.

The binaries are not signed or notarized, so macOS may quarantine a file saved from a browser. `xattr -d com.apple.quarantine <file>` clears that. `curl` and `gh release download` never set it.

The compiled CLI downloads the Kernel that matches its version and verifies it against `SHA256SUMS`. Set `KONAE_KERNEL_BIN` to select a local Kernel build. [The CLI](./cli.md) covers installation and `dev`.

### How the workflow builds it

For each Linux architecture, Release looks for the Functions bundle that `main` built from the same runner sources, build script, Dockerfile, ignore rules and base image digests. A cache miss builds the bundle once for both images. The image jobs check the architecture, permissions and SHA-256 of both runners and the Wasm preparer before packaging them. Each Dockerfile checks the hashes again.

The [Functions workflow](../.github/workflows/functions-runner.yml) also caches the `dependencies` stage of each Rust image on `main`. That stage compiles dependencies with empty local crates at a fixed workspace version. The final build copies the original Cargo manifest, lockfile and sources back in and runs Cargo with `--locked`. A version bump alone can reuse the dependency layer. A tag pushed alongside a change to the dependencies or runners may need to build them before the cache is ready.

Before tagging a Konae image, the native runner pulls the previous release and the candidate by digest, rehearses the round trip, and extracts both binaries. It runs 30 handoffs of the candidate and retains `upgrade.json` and `capacity.json`. The upgrade and rollback must both pass.

The runner alternates the order of the candidate and reference across three to five paired load trials. Each trial uses one dormant app and takes 500 samples per phase. The runner can stop once it has three valid reference runs and each candidate load has three latency ratios below 1.2. The remaining trials cannot push the median of five to 1.2.

The workflow compares both versions on the same worker. A load blocks tagging when its median latency ratio reaches 1.2 and is at least 10% worse than the median ratio of `LATENCY_REFERENCE_IMAGE`. A failed request, a late load generator or an idle p95 of 10 ms also blocks. The reference stays the same between releases, so small losses add up until they block. The log and the `latency` field of `capacity.json` give the change for each load. Only the owner of Konae changes the reference.

The [operator rehearsal](operate.md#supervise-a-kernel-update) uses the installed digest, checks session continuity and repeats the trials at 100 and 1,000 additional apps. A release cannot certify the installation's reverse proxy, supervisor or storage provider.

The Kernel speaks `konae-functions-ipc/7` to the runner and `konae-functions-wasm/1` to the preparer. Published bundles use `konae-functions/1`. Package the Kernel, runners and preparer from the same build. Restart the service when you upgrade, so the Kernel retires workers from the previous version.

| Job | What it does |
| --- | --- |
| `prepare` | Validates the version and extracts the changelog section |
| `binaries` | Builds the Kernel and CLI for each configured platform |
| `functions-runner` | Restores or builds one Functions bundle per Linux architecture |
| `images` | Pushes each product for each architecture by digest |
| `merge` | Joins the two digests under `X.Y.Z`, `X.Y` and `latest` |
| `release` | Attaches the eight binaries and `SHA256SUMS` after both images and all binaries are available |

The `linux/arm64` runner and images build on `ubuntu-24.04-arm`, a native runner, not under QEMU. The image stage compiles `rusqlite`'s bundled SQLite and `ring` from C. The Dockerfiles name no architecture, and their base images (`oven/bun`, `rust`, `debian:bookworm-slim`) are multi-arch. The macOS binaries build on `macos-15` and `macos-15-intel`.

After the first release, set each package's visibility to Public under the repository's Packages settings, or GHCR keeps them private to the account.

## Release from your machine

Use this path when a deploy cannot wait for Actions, for example during a rollout when each fix has to reach the installation within minutes.

The script builds one `linux/amd64` runner artifact and passes it to both image builds, matching the workflow's reuse for each architecture. It publishes no binaries and no arm64 image, and it replaces each tag with a single-architecture image. An arm64 machine pulling a tag that a local release wrote gets the amd64 image and runs it under emulation, until the tag push runs Actions and writes the multi-arch images again.

1. **Prepare the commit.** Follow steps 1 to 4 of [Cut a release](#cut-a-release) for the Changelog section, both version fields and the commit. The script refuses a working tree with uncommitted changes, because it labels the images with the commit at `HEAD`.
2. **Log in to GHCR.** The script needs `jq`. Log Docker in to GHCR once, with a GitHub token that has `write:packages`.

   ```sh
   docker login ghcr.io -u <github-user>
   ```

3. **Check the plan, then run it.**

   ```sh
   bun run release:local -- --dry-run
   bun run release:local
   ```

   `release:local` builds `linux/amd64` only and replaces the tag's manifest, so a tag the workflow published loses its arm64 half. Use it for an installation that pulls amd64, or let the workflow publish the release.

Before it builds, the script checks these:

- `package.json`, `kernel-rs/Cargo.toml` and a `## [X.Y.Z]` section of `CHANGELOG.md` agree.
- `docker buildx` can build `linux/amd64`.
- Docker holds a GHCR login. For the login it reads which registries have credentials, never the credentials themselves.

It exports `HEAD` with `git archive` and builds from that copy, as Actions builds from a fresh checkout. Then it pushes `ghcr.io/danibram/konae` and `ghcr.io/danibram/konae-kernel` as `X.Y.Z`, `X.Y` and `latest`, and prints each pushed digest and the image line your deploy needs.

| Flag | Effect |
| --- | --- |
| `--dry-run` | Runs the local checks, then prints every build and push command without running it. A Docker check that fails is reported and the plan is still printed. |
| `--no-push` | Builds both images and loads them into local Docker. Needs no GHCR login. |
| `--overwrite` | Pushes even when `X.Y.Z` is already on GHCR. Without it the script refuses, and when only one of the two images is there it says an earlier run stopped halfway. |
| `--any-host` | Allows a host other than macOS, such as a Linux workstation. |

The build runs on your machine and only there. The server pulls the pushed image. It never builds it and never receives the repository or `kernel-rs/target`. The script runs only on macOS unless you pass `--any-host`, so it does not run on the server by mistake. `KONAE_RELEASE_REGISTRY` and `KONAE_RELEASE_OWNER` change the registry and the account it pushes to. They default to `ghcr.io` and `danibram`.

### Bump the version for every deploy

Bump the version for every image you deploy. A deploy that names `ghcr.io/danibram/konae:X.Y.Z` starts a new image only when that tag is new to the server. Podman, and NixOS `oci-containers` by default, pull an image only when it is missing, and an unchanged image line does not restart the container. When you replace a version with `--overwrite`, set your deploy's image to the printed `ghcr.io/danibram/konae@sha256:...` instead. A new digest changes the image line, so the server pulls and restarts.

The script creates no git tag and no GitHub Release. Push the tag afterwards when you want the Release page, the binaries and the arm64 images. Actions then builds again and moves `X.Y.Z`, `X.Y` and `latest` to new digests. A deploy pinned by digest keeps running the local build for as long as GHCR keeps that untagged version.

### Disk for the amd64 build

On Apple Silicon, Docker Desktop builds `linux/amd64` under emulation inside its own virtual disk, not in the repository. The Rust stage compiles the dependencies and the release binary of `konae` or `kernel` there. Its layers stay in the BuildKit cache between builds. Check its size before a release and clear it when the disk is tight:

```sh
docker buildx du
docker buildx prune
```

Raise the disk limit under Docker Desktop's Settings, Resources, when a build fails with `no space left on device`. The `gha` cache the workflow uses has no local equivalent. The local cache makes the second build faster.

## Use a published image

An installation that runs Konae pulls the Konae image.

```sh
docker pull ghcr.io/danibram/konae:X.Y.Z
```

It answers the editor on the editor host, such as `app.<domain>`, beside the owner's MCP. An empty `KONAE_EDITOR_DIR` turns the editor off.

An exported app folder's Compose file reads `KONAE_KERNEL_IMAGE` from `.env`.

```sh
KONAE_KERNEL_IMAGE=ghcr.io/danibram/konae-kernel:X.Y.Z
```

[Operate an installation](./operate.md) and [Take the app elsewhere](./guides/take-the-app-elsewhere.md) cover the rest of the run.

## Read next

- [Konae architecture](./architecture.md)
- [Operate an installation](./operate.md)
- [CLI](./cli.md)
- [Take the app elsewhere](./guides/take-the-app-elsewhere.md)

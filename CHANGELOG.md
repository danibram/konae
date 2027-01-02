# Changelog

All notable changes to Konae are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

How a release is cut is in [Releasing](./docs/releasing.md).

## [Unreleased]

## [0.37.0] - 2027-01-02

### Added

- A [retained Files destination](./docs/file-intake.md#record-a-file-saved-by-a-signed-in-function) can send an original to File intake without copying its bytes. A scheduled Function can compute a Markdown revision for the Kernel to publish.
- Operators can [grant an authenticated Function](./docs/operate.md#let-a-trusted-app-process-work-after-sign-out) permission to process one app account's queue after sign-out. A grant can keep an idle app open. The grant stays on the installation.
- [OCR page ranges](./docs/guides/extract-text-from-files.md#read-a-page-range) let an app resume a long PDF or extract text and images from Office documents. `KONAE_PROCESSING_TIMEOUT_MS` sets a separate deadline for Intake and background work.
- `KONAE_FILES_MAX_COUNT` raises the file count limit to at most 20,000 per Deployment. The default remains 10,000.

### Changed

- The Kernel caches Server Action definitions up to 256 KiB within the same 1 MiB budget. It keeps separate search indexes when queries alternate between different sets of columns.
- Publication checks for unregistered Files deliveries, pending retained Intake Functions and outstanding work for granted accounts. [Transfers and restores](./docs/file-intake.md#move-and-recover) check that the database matches the retained deliveries in the Files index.
- A request to a [Function](./docs/functions.md) uses less CPU in the Kernel and in the worker. A reply travels in one frame with its body as raw bytes, and the start of a POST body travels with the request. The worker builds the URL and the headers of a request when the handler first reads them. Each request still gets a new instance.
- A Kernel with open apps and no requests wakes less often. The timer that stops idle workers sleeps until the next worker expires, and a request that waits for a worker no longer wakes every 5 ms.
- The Kernel no longer reads its mail queue every 5 seconds when nothing in it is due. New email wakes the mail worker, and a retry wakes it when it falls due. `KONAE_MAIL_WORKER_INTERVAL_MS` now sets how long the worker waits after a pass that failed or left due work, and how often a Kernel in local test mode looks at the queue.
- The Kernel checks the SHA-256 of a prepared Function when it first uses the file and again when the file's identity, size or times change. It checked each time an app loaded the Function.
- While it serves, the Kernel reads a change to an app's `konae.json` within two seconds. It took half a second.
- In a Function on StarlingMonkey, `request.url` and `request.headers` are accessors until the handler first reads them, and promise callbacks can run in a different order. A handler that replaces methods of `Headers`, `Request` or `Response` sees the runtime call fewer of them.
- In a Function on StarlingMonkey, `Headers.name` is now `_Headers`. It was `Headers`. `Request.name` and `Response.name` already were `_Request` and `_Response`. A loop over a `Headers` object now reads the entries the object had when the loop started. A `set` during the loop does not show in it. A `delete` of a name the loop has not reached no longer throws, and the loop still yields that entry. `Headers` now keeps its entries in arrays, so a handler that replaces `Array.prototype.push` or `Array.prototype.indexOf` with a function that behaves differently can lose the headers of its reply or get a 500.
- In a Function on StarlingMonkey, a POST handler that calls an action before it reads the request body can now pass with a larger body. The rule has not changed. Read the whole body before the first action. The Kernel refuses the action with `function.request-body-incomplete` if it has not received the whole body by then. The start of the body now travels with the request, so the Kernel can receive one more chunk before the handler reads. In a test, the previous version refused every unread body of 64 KiB or more. This version accepted most bodies of 64 KiB to 100 KB that the client sent at once, and refused the others. It still refused bodies of 64 KiB sent in parts and every body of 128 KiB or more.

### Fixed

- A database restore now invalidates cached search results even when the restored snapshot has the same bytes and clearing the write-ahead log leaves the same sequence number.
- A Function can keep `new URL(request.url).searchParams` and use it after reading a large POST body. StarlingMonkey could lose the parameters or return `500 handler_error` when it collected the temporary URL.
- Large builds can reuse package files inside each guest through hard links. Keeping a second copy could exhaust the guest's memory and stop `konae build` with `ENOSPC`.
- `konae build` accepts dependency ranges that combine versions with a release tag, such as `>=3.0.0 || insiders` in Tailwind CSS plugins.
- On S3, the Kernel reopens a sleeping app when an email retry or a notice receipt is due. Delivery used to wait for the next visitor.
- The editor disables the switch between live and test rows while a save is in progress. It used to ignore clicks on the switch until the save finished.
- When the installation's S3 read window expires during a write, other apps can verify the last confirmed head without waiting for the write to finish.
- With StarlingMonkey on Linux, a Function worker that died could be reported as `worker_memory_limit`. It is now reported as `worker_failed`, and a [File intake](./docs/file-intake.md) job whose worker died records an uncertain outcome where it could record a failed one.

### Removed

- The deno_core engine for Functions. StarlingMonkey was the default since v0.13 and is now the only engine, so apps that never chose another one see no change. The images no longer carry the deno runner, and the Kernel refuses to start with `KONAE_FUNCTIONS_RUNNER_KIND=deno`.

### Upgrade

- If an installation set `KONAE_FUNCTIONS_RUNNER_KIND=deno`, remove that variable, `KONAE_FUNCTIONS_CGROUP` and any `KONAE_FUNCTIONS_RUNNER` that names the deno runner before you change the image. If you added `cap_add: SYS_ADMIN`, `security_opt: apparmor=unconfined` or a delegated cgroup for deno_core, remove those from the service too. StarlingMonkey does not need them.
- A Kernel built from source needs the preparer to publish or serve Functions, as the images already do. Build it with [`scripts/build-functions-runner.sh`](./docs/operate.md#typescript-function-workers). Pass two arguments to `ops/install-functions-tools.sh` if your own Dockerfile calls it, the runner digest and the preparer digest.
- Run the first [guest build](./docs/cli.md#build) with registry access before using `--offline`. The updated install command changes the package cache key.
- Upgrade the [OCR sidecar](./docs/operate.md#deploy-ocr-as-a-sidecar) before the Kernel. Publication and import check both `ocr.scan/1` and `ocr.pages/1` for the shared `ocr.scan` grant. Match the file count limit on recovery targets before importing.
- The new version prepares every published Function again. Run [`prepare-functions`](./docs/operate.md#prepare-functions-before-an-upgrade) with the new image before you change it, so the Functions are ready at the first start.
- The Kernel and the Functions runner now speak `konae-functions-ipc/8`. Install the Kernel, the runner and the preparer from the same release, and restart the service. Mixing the StarlingMonkey runner and Kernel from this release and 0.36.0 returns `503 worker_protocol_mismatch` before the Function runs.

## [0.36.0] - 2027-01-01

### Fixed

- A release that fails before its last step no longer blocks later copies and publishes once the previous version is back in place. If a settings or source file cannot be read, the Kernel stops instead of treating it as missing.
- With SMTP, one refused sender no longer loses the other notices that were waiting. A server that sends the same reply for every message no longer causes failed deliveries to be recorded.
- One failing [File intake](./docs/file-intake.md) job no longer stops the others in the same app. Retries wait longer each time, up to one hour.
- The `auth_signup` MCP tool now refuses when Auth is off or the app only accepts passkeys. Attempts to sign in through OAuth are limited per visitor instead of for the whole app.
- In the owner's data tools, a mutation that starts with `WITH` now runs in a transaction and reports its changes. Editing or deleting a row that no longer exists is refused.
- A stored file or document that cannot be read now answers `503` instead of `404`, so an app can tell a storage failure from a deleted photo.
- An unfinished copy in S3 no longer stops old copies from being pruned.
- Restoring a backup that holds sources and data now changes both or neither. If the sources cannot be restored, the app keeps the rows it had.
- An action that meets a full disk, a damaged database or a busy one now answers `503` instead of `400`, so an app can retry it. Input the action refuses still answers `400`.
- An app on its own domain or on `/p/<name>` now answers `503` instead of `404` while the Kernel cannot read its address. If the Kernel cannot finish checking who may read a file, it answers `503` instead of a shorter list.
- One refused message no longer stops a [File intake mailbox](./docs/file-intake.md#receive-email-attachments). The Kernel logs the reason and continues with the next one.
- A document that keeps failing no longer holds back the other documents of the app, and scheduled work that panics no longer blocks that app until a restart.
- [OCR](./docs/guides/extract-text-from-files.md) now refuses a damaged or password-protected document as invalid input. It keeps the unavailable answer for a missing or stopped tool.
- When an MCP write is refused before it changes anything, such as an expired release plan or a stale source revision, the agent can continue with its next write. It no longer waits for the owner to acknowledge an unknown result.
- A failed owner sign-out now answers `503` instead of reporting success. MCP answers `503` instead of `401` when the Kernel cannot read a credential, so a client keeps a valid token.
- Long owner queries and backups no longer pause other requests on the same worker thread.
- A request that arrives while a database gives up its S3 writer lease is now refused. It could wait forever.
- Finished file receipts and expired sign-in grants of app MCP clients are now deleted. Upload receipts last 24 hours.
- On a phone, the dialog shown after publishing no longer runs past the edge of the screen.
- Publishing an app whose [Functions](./docs/functions.md) call Actions or Files, on an installation with a missing or mismatched Functions runner or preparer, is now refused with the code `function.worker-abi` and a repair hint. The code was `worker_protocol_mismatch`, which Function calls still return with status `503`.
- `KONAE_FILE_MAX_BYTES` must now be below 8 GiB, the largest file an export can hold. The Kernel refuses to start with a higher value.

## [0.35.2] - 2026-12-31

### Fixed

- App signup now accepts passkeys when a provider omits the optional discoverability report. The browser still has to create a discoverable credential. Passkey prompts and registration challenges now share a five-minute timeout.
- Apps can distinguish device failures from unconfirmed passkey prompts through `error.code` and inspect the original browser error in `error.cause`. Rebuild and publish the app to include the updated SDK.
- Shutdown now waits for scheduled copies and disk replication to finish.

### Changed

- The [S3 tests and recovery drills](./README.md#tests) now use RustFS 1.0.4. Run `bun run test:e2e:rustfs` against the local stack or `python3 tests/smoke/with-rustfs.py <command>` for an isolated bucket. Compose now calls the services `rustfs` and `rustfs-init` and keeps the existing `minio-data` volume.
- The [copy tests](./docs/reference/block-copies.md#repeat-the-lab) now count HTTP requests and body bytes through a local proxy. The new counts exclude headers, so they differ from earlier MinIO server metrics.

## [0.35.1] - 2026-12-29

### Fixed

- In **Settings > Access > Users**, you can now [register a first passkey](./docs/accounts-and-access.md#register-the-first-passkey) with a name and optional email. Scan the QR code or open the one-time link on a signed-out phone. If you already invited or approved someone who still has no sign-in method, choose **Passkeys > Create first passkey**. This keeps the account ID, cancels earlier setup links and leaves the email unverified.
- Links for additional passkeys now let you sign in on the same page and check that the account matches before offering to add a key. The passkey page uses the same light and dark themes as the other Konae access pages.

## [0.35.0] - 2026-12-29

### Changed

- With [S3 installation storage](./docs/operate.md#installation-storage-in-s3), publishing many changed files takes less time. The Kernel stores up to eight at once, where it stored one after another. In a local test with simulated S3 delays, a release with 951 changed files went from 64 to 11 seconds.
- After an import that replaces the data of an app with passkeys, the editor names the address where those passkeys work and says how people can sign in if the hostname changed. `project_import` returns the same text as [`passkeyNotice`](./docs/reference/export-and-import.md#import-into-an-existing-app).
- With [S3 installation storage](./docs/operate.md#installation-storage-in-s3), a Server Action query from an app page can answer while S3 confirms another account's save. It reads the last confirmed rows. Search queries still wait, and every query waits when an upload, a Function or an action with a Signal or notice is next in line.

### Fixed

- `konae dev` and `konae rehearse` now wait until the Kernel accepts HTTP requests. With SMTP intake configured, they could take its startup message for the Kernel's and stop too early.
- `konae test schedule` now hands over the notice of the run at once, so `konae events` lists it without restarting `konae dev`.
- When a signed-in person's page runs a query before their own save is confirmed, the query now waits for that save. If S3 was still confirming another person's save, that read could return the rows without their change.

## [0.34.2] - 2026-12-28

### Fixed

- With an S3 provider that offers HTTP/2, paused downloads no longer hold back other apps. Every S3 request shared one connection, and three paused downloads of large files could fill it. Saves, uploads and other downloads could then fail in all apps until the clients read again. Each download now has its own connection to S3. The Kernel also no longer gives the connection of a paused download to another file, which could happen with any S3 provider. If you use [S3 installation storage](./docs/operate.md#installation-storage-in-s3), upgrade from 0.34.0 or 0.34.1. If you keep only files in S3, earlier versions also have this problem.

## [0.34.1] - 2026-12-28

### Fixed

- With [S3 installation storage](./docs/operate.md#installation-storage-in-s3), a large download now finishes after a long pause. In 0.34.0, S3 could close the connection while the client was paused, and the client received an incomplete file. The Kernel now asks S3 for the remaining bytes of the same object. If the object changed, the download still ends as incomplete.

## [0.34.0] - 2026-12-28

### Changed

- With [S3 installation storage](./docs/operate.md#installation-storage-in-s3), the Kernel now reads large downloads at the client's pace. When a client pauses a full download over 64 KiB, the Kernel no longer queues the rest of the file in memory. Range requests still verify the whole file before sending any bytes.

## [0.33.0] - 2026-12-28

### Changed

- With [S3 installation storage](./docs/operate.md#installation-storage-in-s3), browsers receive files over 64 KiB while S3 sends them. Before, the Kernel read the whole file into memory first. If the stored bytes do not match their SHA-256, the Kernel closes the connection before the last byte and the browser reports an incomplete download. A file over 64 KiB carries a weak `ETag` in every answer, so a browser starts an interrupted download again. A client that resumes with `Range` and no `If-Range` can keep damaged bytes. Smaller files and range requests still answer HTTP 503.
- After a pause, the Kernel starts to check the app in S3 while it checks the installation. This covers an app's hostname and its custom domain. A path address keeps the old order. If S3 does not answer the early check, the request runs its own check.
- A small write whose lease expired claims it with the request that saves the data. Before, the claim took two more S3 requests.

### Fixed

- The Kernel no longer starts with installation storage or app recovery on an S3 store that ignores conditional writes. Two Kernels could overwrite each other's confirmed saves there. Garage 2.4.1 is one of those stores. If yours is refused after the upgrade, [move the bucket to another store](./docs/operate.md#stores-that-enforce-conditional-writes).
- Downloading a file or an issued PDF from S3 no longer makes the app's other queries and writes wait until the download ends.
- With one folder per app in the bucket, S3 refuses an upload that would replace a stored file with other contents.
- A `HEAD` request and a request for an empty file ignore `Range`.

## [0.32.0] - 2026-12-27

### Changed

- Small writes to an app's business database in [S3 installation storage](./docs/operate.md#installation-storage-in-s3) normally take one conditional PUT while the writer holds its lease. Existing buckets, historical copies and restore points need no conversion.
- Before returning to 0.31.0, use the new Kernel to [verify and restore the whole installation](./docs/operate.md#return-to-0310). The older Kernel cannot open a live head that contains WAL pages.

### Fixed

- A small write after a large transaction can now finish even when transferring the WAL takes longer than one lease. The writer renews its lease during the transfer and stops if another Kernel takes over.
- A full restore now seals the last WAL segment of deleted apps so 0.31.0 can sweep them after rollback. If sealing fails, the Kernel warns the operator to stay on the new version.
- Verifying a restore point no longer uploads sources to the bucket.
- The sweep checks the exact WAL links before deleting objects. An older copy occupying the same sequence range can no longer hide a missing segment.

## [0.31.0] - 2026-12-27

### Added

- On experimental [disk-async installations](./docs/disk-async.md#require-s3-for-selected-actions) with full replication, set `KONAE_STORAGE_DURABLE_ACTIONS` to require a verified S3 copy for selected Server Actions. This also covers HTTP POST requests to Functions that allow those actions. If confirmation fails or takes over 30 seconds, the Kernel returns HTTP 503. The local write still stands. Check the result before retrying a direct action.
- Publish [static assets](./docs/cli.md#publish-static-assets) with the CLI or owner MCP. Each release can carry up to 256 MiB of media and other files alongside the 16 MiB build. Managed reviews serve the selected files, and Konae checks HTML and CSS references before publication.
- Owners can [verify a user](./docs/guides/invite-people.md#verify-a-user) from the account row without sending email. For a pending account, the owner gets a one-time link to share privately so the person can choose a password. The list distinguishes owner approval from a confirmed email address.
- Owners can also send a verification link from the account row when the person needs to confirm their email.

### Changed

- Settings > Access > Users brings accounts, invitations, signup rules, passkeys and Google sign-in together. Old Sign-in bookmarks open Users.
- Apps with many published pages spend less time matching requests to routes, serving static files and building sitemaps. The Kernel also does less work when reopening apps and resuming queued tasks after a restart.
- The Kernel loads account details in batches, sorts only the files on the requested page and calculates latency percentiles only for the series shown in Usage. The database editor can reuse one SQL statement for several edits in the same column.
- The Kernel checks upload quotas and clears expired transfers using indexed lookups. Restoring a backup uses less memory, and repeated blocks take fewer reads.

### Fixed

- The editor stops showing an invitation link when you replace or revoke it, or verify the account yourself.
- In a passkeys-only app, owners can now [reset access](./docs/accounts-and-access.md#recover-a-lost-passkey) for people who accepted an invitation by email. A replacement passkey keeps the same account, rows and files.

## [0.30.3] - 2026-12-25

0.30.1 and 0.30.2 were never published. This version has their changes.

### Fixed

- Adding a file to an app no longer downloads the app's older uploads. An early release stored uploads without their SHA-256 digest, and each new upload downloaded all of those files from the bucket to compute it again. In a test with 275 such files and 50 ms per bucket request, an upload took 20 seconds and now takes 1 second.
- `konae` and `kernel` refuse a word that is not one of their commands. Before, a mistyped command started a server. With installation storage that second server could take the bucket from the one in service, and its apps answered 503 until a restart.
- A server that cannot listen on its port stops before it opens the installation storage. Before, it took the bucket first and then stopped.
- `konae restore --copy` accepts a time such as `2026-12-24T09:55:44Z`, as the guide says. Before, it accepted only the format of `restore --list`.
- When a Function throws, the error names the function and the position where it happened, such as `handle@app.mjs:12:7`. Before, the owner read `p.mjs:12:7`.
- A Function that throws an error with a very long line in its stack answers at once. Before, a line of a few thousand characters could keep the Function busy until its time limit, and the owner never saw the error.

### Upgrade

- The new version prepares every published Function again. Run [`prepare-functions`](./docs/operate.md#prepare-functions-before-an-upgrade) with the new image before you change it, so the Functions are ready at the first start.

## [0.30.0] - 2026-12-24

### Added

- `storage-migrate stage-s3` and `to-s3` move an installation that already exists to one folder per app in its own bucket, with its apps, accounts, uploads, unpublished projects, owner backups and the data of deleted projects. The old objects stay until `storage-migrate retire` lists them and the operator confirms that list. After the move, 0.30 refuses to start on the old volume, and app users have to sign in again once. [The steps](./docs/operate.md#move-an-installation-to-one-folder-per-app) say how to go back and what to do after an interruption.

### Changed

- A new installation keeps one folder per app in its bucket, `apps/<app>/`, with the app's rows, accounts, usage, secrets, sources, build and uploads. Before, an app was spread over folders named after hashes, the installation's folder and the root of the bucket. Objects are now compressed before they are encrypted. An installation that already exists keeps its layout, and can still go back to 0.29.1, until its operator converts it. [ADR-0027](./docs/adr/0027-each-app-has-one-folder-in-the-bucket.md) describes the folders.
- With installation storage, a new snapshot of a database uploads only the blocks that changed. Before, the first write after five minutes uploaded the whole database again and waited for it. The Kernel now rotates a snapshot after 32 MiB of changes or 64 segments, and never because of its age.
- With one folder per app, the hourly round writes restore points instead of copies. A point names history that the bucket already holds, so it copies nothing, and an app that nobody opens causes no request. If `KONAE_COPY_DIR` also keeps copies in a folder, each round still reads four small objects per app to see whether something changed. `konae restore --list` shows the points, `--app` returns one app to a point and `--export` writes a complete copy to a folder outside the bucket. An app returns with the build it had. A restore first writes a point with the state it replaces. [ADR-0028](./docs/adr/0028-a-restore-point-names-what-the-bucket-already-holds.md) has the reasons.
- With one folder per app, an upload is stored once. Before, the bucket held each upload twice and an upload waited for both writes. A deleted file stops opening at once, and its bytes leave the bucket after the last restore point that has them. An import that brings other contents under the ID of a stored file is refused, because the points name that file. Give new contents an ID of their own. The key of an upload is always its file ID, so `files-place` refuses there, and a conversion returns the uploads it had named to their IDs.
- The Kernel removes the objects that neither the current data nor a kept point needs. It keeps every point for 48 hours after the next one, and the last one of each day for 30 days. `KONAE_STORAGE_SWEEP_SECONDS` sets how long an unused object waits, one day by default, and `0` keeps every object.
- An offline restore waits for the leases of the server that stopped. Before, it could stop halfway and ask you to start again.
- Deleting a project removes its access and keeps its data. Its addresses stop answering at once and can be used by another app, and no tool can open it again. The installation keeps the stored rows, accounts, uploaded files and sources, and records who owned the project in `installation_deleted_projects`. The ID of a deleted project cannot be used again. Before, Konae promised to delete everything, removed the uploaded files and left the rest in the bucket. To erase a person's data, delete it from the app before you delete the project.
- Functions take less work from the server. In a test with six busy apps and the default engine, the Kernel spent 27% to 39% less CPU on each request, and the server answered 7% to 21% more requests per second, depending on the Function. The limits, the isolation of each request and the memory per app stay as they were.

### Fixed

- Local copies that a recovery from the bucket set aside no longer fill the disk. The Kernel removes them after 30 days, when it starts, with the folders of recoveries that stopped halfway.
- Restoring one app works when it has a saved draft that is not published. The draft of that time returns with it. Before, the restore refused the point.
- Restoring a whole installation brings back an app that was published again after the chosen time. Before, that app answered 404, because the folder on the disk still held the newer publication.
- An app that received an import opens on another machine with its published build. Before, the bucket did not keep the build until the next change of the app, and the app answered 404.
- A first publish that the bucket refuses can be tried again. Before, the project could not be published any more, also after a restart.
- Another machine can write to the apps as soon as `konae restore` or a `kernel` command such as `kernel import` ends. Before, those apps refused writes from it for up to one lease time.
- An installation restored to an earlier time on an empty disk serves its apps again, with the build and the uploaded files of that time. Before, the apps answered 404 and a file deleted after the copy did not return.
- Konae can prepare Functions on a machine with 16 CPUs. The preparation reserved address space for every compiler thread and reached its own memory limit, so a release with Functions could fail there with `init_failed`.
- A release with Functions no longer fails now and then with `No such file or directory`. While Konae prepared a Function it measured its work folder, and it stopped when a temporary file went away in the middle.
- On an empty disk, an app's owner backups disappeared from the list when the app first opened and came back at the next restart. They now stay in the list.

### Upgrade

- Update the Kernel before the editor.
- An installation in S3 starts on 0.30 with the layout it has. Its hourly copies go on as before, and it can go back to 0.29.1.
- To get one folder per app, restore points and uploads stored once, [convert the installation](./docs/operate.md#move-an-installation-to-one-folder-per-app). Konae is stopped meanwhile. App users sign in once more afterwards, and links in emails sent before stop working. You can go back to the old volume until `storage-migrate retire` deletes the old objects.
- After the conversion the Kernel no longer removes old copies under `copies/`. Delete that folder when you no longer need a state from before.
- A new installation in S3 starts with one folder per app. 0.29.1 cannot open it.
- A monitor that reads `copies.targets` in the health report finds `points` in place of `s3` after the conversion.

## [0.29.1] - 2026-12-24

The tag 0.29.0 was never published. This version has its changes. Upgrade from 0.28.0 to this one.

### Added

- **Settings > Access > Sign-in** can let people create an account with only a passkey. They choose a name on the app's sign-in page and confirm on their device, without email or password. The option is off until the owner turns it on, needs signup set to **Open**, and works beside email sign-in or as the only method. Agents set it with `signupPolicy.passkeys`, and it travels with an export.
- An emailed invitation can be accepted with a passkey when the app offers them, as well as with a password or Google. An app that uses only passkeys can now invite people by email too.
- **Settings > Access > Rules** makes a published app private or public at once, without a deploy. Private puts Konae's sign-in page in front of the app and leaves its files, rows and accounts as they are. Agents use the `visibility` option of `module_set` on `auth`.
- A public app can draw its own sign-in, invitation and password pages. `miniapp.auth` has a call for each step: `options`, `signInWithPassword`, `signInWithPasskey`, `signUp`, `signUpWithPasskey`, `requestPasswordReset`, `readLink`, `completeLink` and `continueToApp`. A page at `pages/auth/sign-in.html`, `pages/auth/invitation.html` or `pages/auth/password.html` takes the place of Konae's. Private apps keep Konae's pages.

### Changed

- **Invitation only** replaces **Closed**, which worked the same for anyone the owner invited. Published apps keep their rules, and Konae still reads `closed` in folders, exports and tool calls.
- New apps start with **Invitation only**, public ones included. Visitors still open a public app without an account, but its sign-in page offers no **Create account** until the owner chooses **Open** in the deploy dialog or in **Settings > Access > Sign-in**. Before, a public app started with open signup. An app that is already published keeps its policy.
- App users stay signed in while they use the app. A session ends after seven days without use. It used to end seven days after the sign-in.
- The first link for an account without email lasts seven days, as an emailed invitation does. Links that add a passkey or reset an account still last ten minutes.
- After a signup, Konae says that someone who already has an account gets no email and should sign in or recover the password. With email verification on, the message is the same for every address.
- When an app uses only passkeys and signup is by invitation, its sign-in page says that new people need a link from the owner.
- A deploy, an import or a restored backup can make a public app private and never opens a private one. The command line warns when the folder asks for a public app and the live one is private. An operator's offline restore of a copy still brings back the visibility the app had at that point.
- **Use passkeys only** also appears on public apps, and the editor deploys changes to a public app that uses only passkeys. The server already accepted both.
- `konae build` uses Bun 1.5.0 inside Unkernel to install locked dependencies, check TypeScript and bundle pages and Functions. Keep your `package-lock.json`. Run the first [build](./docs/cli.md#build) after upgrading with registry access to fill the new cache before using `--offline`.
- The editor and exported app folders bundle all declared Functions in one pass. Each Function still gets its own JavaScript module.
- `konae build` accepts the options that TypeScript 7 removed, such as `moduleResolution: "node"` and `target: "ES5"`. It checks those projects with the closest option that remains, so a check can report errors it did not report before.

### Fixed

- Signing in returns to the page the person asked for with every method. With a password or Google they used to land on the front page, while a passkey kept the page. A private app that uses only passkeys also keeps the page when somebody opens it at another of its addresses. `miniapp.auth.signIn()` and `signInWithGoogle()` come back to the page that called them, or to the `returnTo` they name.

### Upgrade

- Update the Kernel before the editor.
- If `konae.json` or a script makes a private app public by publishing, change it with `module_set` on `auth` and `visibility: "public"` instead. It needs `manage_users`.
- To start a new public app with open signup, set `signupPolicy.mode` to `open` in `konae.json` or choose **Open** in the deploy dialog.
- A public app with accounts on needs `acceptSharedOrigin` to turn a path address on, even if signup is by invitation. Paths that are already on keep answering. An app on a path without that acceptance refuses to turn accounts on, open signup or go private until the owner accepts or turns the path off.
- If a public app already serves a page at `/auth/sign-in.html`, `/auth/invitation.html` or `/auth/password.html`, that page now replaces Konae's. Rename it if it does not use the new `miniapp.auth` calls.
- People who signed in before the update sign in once more, because their browser drops the old cookie after seven days.
- Apps saved as **Closed** need no change. After a rollback, 0.28.0 opens them again.
- Konae 0.28.0 refuses an app whose only sign-in method is passkeys unless its signup is `closed`, and this version saves `invitation`. Before you roll back, turn on email and password in those apps and check that signup is **Invitation only**. Earlier versions ignore passkey-only signup.

## [0.28.0] - 2026-12-23

### Added

- Rename an app in **Settings > General**. The live app takes the new name on the next deploy.
- **Uploads** lists the files people added in the published app, with who uploaded each one, who can open it and its size. Agents read the same list with `project_files_list`. Uploader emails need the `manage_users` permission.
- The [App settings](./docs/guides/find-a-setting.md) guide says where each app option is and when a change takes effect.

### Changed

- **Settings** is a workspace tab. It gathers the options that were in **App users**, **Modules** and the app settings dialog. Each section says whether a change applies now or on the next deploy.
- Turning on a feature that needs another one names it and offers to turn on both. Results appear next to the control that caused them.
- **Settings > General** also pauses and deletes the app. The editor and the project list show when an app is in maintenance.
- The browser's address names the open tab and Settings section, so a reload returns to it.
- An import from the editor asks before it replaces the live app, and says when the folder comes from another app.
- **Start over** keeps who can open the app and names the example it puts in place.
- The browser's Back button returns to the previous tab or Settings section of the app.
- **Settings > Connections** takes the key of a service your app calls as well as the secret of one that calls it. Agents already had both through `secret_set`.
- **Test with two accounts** opens the preview as Alice and says what to do next.
- A visitor sees a page instead of JSON where no app exists, and a plain sentence while an app is in maintenance. Programs still get JSON.
- `project_inspect` says when the app is in maintenance, as `projects_list` does.
- `modules_read` says in `seo.current.listed` whether search engines can list the app, and the editor explains why a private app is not listed.
- A one-time API key or FTPS password stays on screen until you confirm that you copied it.
- **Settings > Access > Sign-in** says why passkeys have to stay on. The owner can no longer change passkeys while the app is in maintenance, like the other account changes.
- **Settings > Features** says what **Who can open uploaded files** does to public files before you change it.
- The deploy dialog and the live rows say when the app is in maintenance and refuses changes.
- The sign-in page of an app with an allowlist says that only listed addresses can join, and a passkeys-only app shows its own name there.
- The File gallery example has a **Sign out** button.
- The deploy dialog names a feature that the draft uses and the live app has off, with a link to turn it on. It also names the actions a page calls and `actions.json` does not declare.
- An app in maintenance can be deleted, in the editor and with `project_delete`.
- An error in the JSON of `actions.json` has a button that goes to its line.
- Invitation and password pages say that a password needs at least 8 characters.
- The app you get before you connect a model no longer shows your request as its subtitle.
- Links between docs pages work without JavaScript, and the home demo shows the domain where apps are served.

### Fixed

- **What happened** no longer shows a database error in an app that never called another service.
- An app open in two tabs says when the other tab changed it, before its first deploy too, and offers to load the saved version.
- Inserting a row names the fields that are missing, and a number column refuses text.
- Saving who can create an account no longer reports a failure after it succeeds.
- A renamed app can be deleted by its new name. Renaming an app before its first deploy also changes the address it gets and its name in Usage.
- The first deploy keeps the access choices made in its dialog when you close and reopen it.
- Creating a user without an email says that it turns passkeys on for the app.
- A switch keeps keyboard focus after it changes. Dialogs opened from Settings block the page behind them.
- Refusals to turn a feature off use the names shown in the editor and say what to change first.
- Unsaved settings stay when you change section, tab or project. Leaving the page asks first.
- **Deploy changes** is highlighted only when the draft differs from the live app.
- While `konae dev` runs, `konae test schedule`, `konae test reply` and the test account invitation work again. The Kernel refused them because it was in use.
- `miniapp.auth.signIn()` opens the sign-in page of a private app after someone signs out. It used to stop with an error.
- Creating a user with an email, and resending an invitation, show the link when the installation sends no email. A resend that fails says so.
- On an installation that sends no email, resuming a suspended person who never accepted an invitation leaves the account pending.
- A deleted `schema.sql` or `actions.json` can be created again.
- Edits made while Konae does not answer are saved when it answers again, and closing the page before that asks first. A save whose answer was lost is no longer reported as a change from another tab.
- A double click no longer closes the dialog it opened, creates a project and opens another one, or discards what you typed in a dialog.
- Keyboard focus stays in place after you save, send, move, revoke, suspend or restore, and screen readers announce the result.
- Docs search finds pages that hold the main words of a query, in any order.

## [0.27.0] - 2026-12-22

### Added

- The deploy dialog shows who can open the app, who can join and which rows the starting template shares. In Preview, switch between a visitor and two test accounts before publishing.
- For a private app, choose **Passkeys only** and **Create my account and enter**. Invite others by name with individual QR codes or one-use links. Each person registers a passkey on their own device. Links expire after ten minutes and can be cancelled separately.
- Customers with verified email can add and remove passkeys at `/_konae/passkeys`. Apps can open that page with `miniapp.auth.managePasskeys()`. Customers keep their account ID, data and permissions. Visitors can still read public pages.
- A public form can accept messages from anyone. The owner chooses which app accounts can read the inbox.
- Konae Home serves Markdown to clients that request it, including a Markdown 404 with status 404. Responses vary by `Accept`. HTTP `Link` headers point to discovery files under `/.well-known/`, including the API, AI and agent skills catalogs. The MCP server card describes the service without opening the protected MCP endpoint.

### Changed

- When passkeys are on, verifying a new domain keeps sign-in at the generated address until the owner selects the custom domain. Existing domains keep their current setting. Users need a new passkey if the hostname changes.
- Export and import now explain which accounts and credentials travel with an app. A replacement import keeps current passwords, verification, passkeys and suspensions for matching accounts and rejects a different email for the same ID.

### Security

- Adding the first owner passkey no longer grants access to installation totals. Existing grants remain in place. Operators can review and change them with `owner-dashboard-grant` and `owner-dashboard-revoke`.
- Support sessions cannot manage a customer's passkeys. Self-service changes require a password or recent Google or passkey sign-in. Revoking a key ends the account's sessions. Retrying an interrupted revocation records it at the backup destination.

## [0.26.0] - 2026-12-22

### Added

- Public apps can offer passkeys at `/_konae/login` while visitors continue to browse without signing in. In **Access > Users**, choose **Manage > Add passkey** on an existing account to keep its ID, permissions and other sign-in methods.

### Changed

- A scheduled copy downloads only new history objects. It used to download the whole history of every app from S3, then every file already stored in the S3 copy. It now keeps the encrypted history objects in `.copy-objects/`, which needs about as much disk as that history.
- An S3 copy compares the ETags of files it checked before instead of downloading them. Once a week a copy downloads and checks everything again. `lastFullCheckAt` in the copy health shows when.
- A change to a database uploads its new segments and any new snapshot. It used to upload the app files and older segments of that database again under new names.

### Fixed

- When S3 fails while an app saves to two of its databases, the next request restores both. Before, the app could refuse requests for about a second.

### Upgrade

- Konae 0.25.1 and earlier cannot restore an installation copy made by this version if it holds apps with S3 history. This version restores older copies. Keep the new binary for a restore after you upgrade.
- Konae 0.25.1 and earlier refuse the settings of a public app that uses passkeys. Before you roll back, turn passkeys off in those apps.

## [0.25.1] - 2026-12-22

### Fixed

- A refused path address or custom domain, such as a name another app holds, no longer closes the app until a restart.
- If S3 fails while an owner publishes an app, changes its address, modules or contact email, or toggles maintenance, the app reopens from its confirmed history without a restart. When S3 stored the change but its reply was lost, the app reopens with the change. Read it back before you repeat it.
- An app that recovers a changed setting from S3 keeps its published build. Before, its pages returned 404 until the owner rebuilt it.
- An S3 failure while Konae records a sent email or an outbound call no longer blocks installation copies until a restart.
- When an app reopens after an S3 failure, Konae marks each outbound call it had started as failed, as a restart does. It cannot tell whether the call left, so it does not send it again.
- The Kernel log shows the full cause of an availability incident.

## [0.25.0] - 2026-12-22

### Added

- The experimental [disk-async mode](./docs/disk-async.md) lets a single Kernel serve resident apps, accept writes and restart from persistent disk during an S3 outage. Choose whether to replicate databases, assets or both. Only `all` supports a full restore.
- Operators can [verify a complete installation copy](./docs/operate.md#check-a-complete-installation-copy-in-isolation) on an isolated host before a recovery.
- `prepare-functions` fills the Functions cache for a new version while the current Kernel keeps serving. It names any app whose Functions the new version refuses.

### Changed

- With synchronous S3 storage, the Kernel renews writer leases on demand. Set `KONAE_STORAGE_REVALIDATE_SECONDS` to control how long reads can reuse a verified database head. The default is five seconds.
- Failed copies retry per destination after one minute, then five minutes, then every fifteen minutes. A shorter copy interval caps these delays.
- StarlingMonkey Functions spend less time creating and clearing the instance for each request on Linux. The worker maps the prepared memory from a read-only file and copies only the pages a request writes. Each request still gets a new instance. Kernels without `PAGEMAP_SCAN` keep copying the whole initial memory.
- On Linux, a worker decides which Functions to keep loaded from the memory it uses. It counted whole file sizes before, so an app that alternated six Functions on amd64 could load one again on most requests. How many fit in the 256 MiB limit depends on the kernel. Six stayed loaded on one amd64 test machine and five on Linux 7.0.
- Preparing a Function can take up to 30 seconds instead of 10, so a small or busy server can finish it.
- Usage reuses its SQLite statements within a batch and deletes old Function timings by range, which takes less Kernel CPU per request.

### Fixed

- When an app or its storage is unavailable, a visitor now sees a page in English or Spanish with an incident reference. The Kernel log has the cause under the same reference. After an unconfirmed write, the message says to check whether the change was saved before repeating it.
- After S3 interrupts a database write, the Kernel can recover the last confirmed SQLite history without a restart. Check the result before resubmitting the write.
- An S3 failure during a file upload no longer stops the app until a restart. The Kernel closes the app and the next request reopens it from S3.
- An S3 failure while queuing an account email no longer stops every app until a restart.
- A copy that finishes but cannot delete older copies waits for the next interval instead of copying everything again.
- On an open app, password sign-in, session checks and plain SQL actions can continue when the usage or secrets database is unavailable.
- A slow S3 answer could make Konae drop its own writer lease and refuse writes until a restart. Konae now repeats the same renewal and keeps the lease when S3 already accepted it.
- An app database whose S3 check failed while it closed stayed unavailable. The next access now checks it again.

### Upgrade notes

- The StarlingMonkey runner now uses Wasmtime 48.0.11. Upgrade the Kernel and the runner together.
- The new version prepares published Functions again, one app at a time. One Function took 25 seconds on a server with two shared CPUs. With local storage, the Kernel does not listen until it finishes. With synchronous S3 storage, each app prepares its Functions when it first opens, so its first visitor waits. Run `prepare-functions` from the new image before you switch, while the current version keeps serving. See [Prepare Functions before an upgrade](docs/operate.md#prepare-functions-before-an-upgrade).
- Existing installations keep their storage mode. Switching to `disk-async` requires an offline migration, an exclusively attached volume and a separate persistent directory at `KONAE_STORAGE_AUTHORITY_DIR` for writer ownership and revocations. If the primary volume is lost, S3 can recover data only through the last completed copy.
- A full disk restore stays in maintenance until the operator reviews app permissions and reconciles the revocation history with the original authority. Disk restores refuse `reconcile --without-record`.
- If S3 fails while an owner publishes an app, changes its address or toggles maintenance, that app can stay closed until the Kernel restarts. Wait for S3 to recover before making those changes.

## [0.24.1] - 2026-12-17

### Fixed

- On installations that store the owner database in S3, adding or removing an owner passkey or viewing installation counts could block other requests. Konae now writes each audit entry through the database connection it already holds.
- If registration stalled after saving your passkey, sign in with that key. You can keep the existing entry in your password manager.

## [0.24.0] - 2026-12-17

### Added

- Native Konae owners can register passkeys in **Owner account** and use them to sign in. Passwords remain available for recovery.
- **Owner account > Installation** shows counts of owners, projects, deployments and app databases. The first native owner's first passkey gets access automatically. Each read requires passkey verification.

### Upgrade notes

- On upgrade, Konae selects the earliest native owner. The operator can grant or revoke access for individual keys with `owner-dashboard-grant` and `owner-dashboard-revoke`.
- A password reset clears that owner's passkeys. A full installation restore clears all owner passkeys and dashboard grants. Register replacement keys and have the operator grant access again.

## [0.23.0] - 2026-12-16

### Upgrade notes

- Update the Kernel before the editor. Existing apps keep their sign-in settings. Once you enable passkeys alongside passwords or Google, keep a Kernel that supports those methods together.

### Added

- Create named users and manage their passkeys in **Access > Users > App accounts**. Private apps can keep password and Google sign-in while adding passkeys. An active user signs in before adding a key. An account without email can start with a single passkey.

## [0.22.0] - 2026-12-16

### Upgrade notes

- Update the Kernel before installing the new editor. Existing email and Google accounts keep their sign-in methods. After enrolling passkey users, keep a Kernel that supports the new identity schema.
- Passkeys require a private app on its own HTTPS hostname with signup closed. To switch an existing app, it must have no accounts or pending invitations. A hostname change requires enrolling again on the new host.

### Added

- Choose **Passkeys only** on first publish or in **Access > Users**. Create a named app account without email, register on the device, add a second passkey, revoke a lost key or reset access while keeping the same private rows and files.
- Export and restore passkey accounts with their public keys and access rules. The Kernel keeps revocations and suspensions across data replacements and restores, including backups made before passkeys existed.

### Fixed

- Owner screens now keep the Refugio colors and typography from Projects. App previews keep the design selected for each app.
- Project cards hide missing edit dates instead of showing January 1, 1970. They compare saved source digests when available to avoid false unpublished-change warnings before files load.

## [0.21.0] - 2026-12-14

### Upgrade notes

- If you install the editor separately, update Konae to 0.21.0 before switching to the new editor. The SQLite editor uses the new query operation and table filters on the live app.

### Added

- The [SQLite editor](https://github.com/danibram/konae/blob/v0.21.0/docs/guides/first-app-from-the-editor.md) lets you filter and sort whole tables, save several cell edits together and export all matching rows as CSV. SQL tabs can run a selection and export results as CSV or JSON.
- You can review an agent's query before it runs on test rows or the live app. Results stay private until you choose which cells to share with the model.
- The owner MCP now accepts a single SELECT with a numeric LIMIT of 1 to 1000 through the read-only `database_execute` query operation. Cell edits check the previous values before saving.
- New apps can use [Refugio or Neutral](https://github.com/danibram/konae/blob/v0.21.0/docs/design-system.md#variants) in light and dark mode. Project titles suggest a pixel icon. Choose another motif in Projects to override it in this browser.

### Changed

- Refugio now styles the home page, docs, project list, invitations and sign-in. The Órbita editor uses Neutral.
- On phones, search for files by path and switch between code and Preview without losing each file's selection or scroll position. In Data, you can switch tables, edit a row and run SQL on a narrow screen.

### Fixed

- A browser build failure now shows up in Preview and leaves the rest of the editor usable.
- The Kernel keeps the published artifact version when a rebuild reproduces the same files and server bundle.
- Opening an installed S3 app after an upgrade or SQLite cache eviction could take a minute for a project with hundreds of source files. The Kernel now verifies the installed publication against the current S3 manifest independently of SQLite. It excludes staged and retired source folders from new app cuts and skips them when opening older publications.

## [0.20.0] - 2026-12-13

### Upgrade notes

- Schedule a maintenance window when upgrading from 0.19.0. Users must sign in again after that upgrade or a rollback to 0.19.0. Both transitions preserve accounts, rows and private files. Keep the previous image and configuration together and verify a restore before switching.
- On later [clean restarts on the same volume](https://github.com/danibram/konae/blob/v0.20.0/docs/operate.md#restart-on-the-same-volume), sessions survive when the installation and identity databases match the state confirmed in S3. After a crash, users must sign in again.
- Enable the inherited listener and external editor only on compatible images. The first transfer of the listening port to systemd requires a stop. Use a fresh upstream connection for each request so the proxy can queue writes during a restart.

### Added

- Operators can [update or roll back the editor](https://github.com/danibram/konae/blob/v0.20.0/docs/operate.md#update-the-editor-independently) without restarting the Kernel. Set `KONAE_EDITOR_DIR`, install a build with its `editor-sha256.json` inventory and keep earlier assets available for open tabs.
- Unix supervisors can [queue new HTTP connections](https://github.com/danibram/konae/blob/v0.20.0/docs/operate.md#keep-http-connections-queued-during-an-upgrade) across Kernel restarts with `KONAE_LISTEN_FD`. The [deployment verifier](https://github.com/danibram/konae/blob/v0.20.0/docs/operate.md#verify-an-upgrade) checks health, a published page and a signed-in query through the proxy.
- With `KONAE_STORAGE_PUBLISHED_BUILDS`, selected apps can [recover the exact published build from S3](https://github.com/danibram/konae/blob/v0.20.0/docs/operate.md#keep-exact-published-artifacts-in-installation-storage) and serve eligible public HTML and assets while SQLite stays closed. Older recovery points may require a rebuild.
- Operators can [verify a signed split v3 copy in isolation](https://github.com/danibram/konae/blob/v0.20.0/docs/operate.md#verify-one-app-while-other-apps-run). On Unix, [live restore](https://github.com/danibram/konae/blob/v0.20.0/docs/operate.md#restore-one-running-app) can rewind one app on the same publication while other apps keep serving. The selected app loses later changes and its users must sign in again.
- `KONAE_STORAGE_RESERVE_BYTES` lets the Kernel discard closed SQLite images under [disk pressure](https://github.com/danibram/konae/blob/v0.20.0/docs/operate.md#check-storage-pressure).

### Changed

- Opening an app checks its file index without downloading uploads. The Kernel verifies each file when requested. A corrupt upload can fail independently of a page or query.
- Browser uploads release the installation's SQLite writer before transferring bytes. Requests for an open app can reuse its admission while another app confirms a write.
- Startup skips redundant SQLite snapshots and leaves overdue snapshots to background maintenance. The Kernel reuses read-only identity connections and checks the current storage lease on each use.
- Release automation tests upgrades, rollback and performance on both Linux architectures before publishing image tags.

### Fixed

- A copy made before a module existed can now pass the publication check when the missing module has its default disabled settings. Changed options or permissions still block the restore.
- A restored installation could fail to start with `database is locked` while opening owner accounts. The Kernel now switches the local installation database to WAL mode before background workers start reading.
- A reader holding the SQLite write-ahead log open during shutdown could cause the next restart to lose sessions. The Kernel now takes a consistent snapshot in that case.
- Reopening an unchanged app preserves the published format of `deployment.json`. A legacy `fileAccess` setting no longer blocks startup when the Files module grants the same access to all signed-in app users.
- Scheduled copies wait for an active restore. A route that needs a rebuild waits for the published app to be ready.

## [0.19.0] - 2026-12-12

### Added

- Choose Neutral, Linear or Pasaje and an optional accent color when starting an app from a description or a template. The app keeps its stylesheet when exported.
- Use `konae init --dir my-app --design-system linear --accent '#146c60'` or pass `designSystem` and `accent` to MCP `project_create`. The editor, build agent and MCP clients share the [app design guide](https://github.com/danibram/konae/blob/main/docs/design-system.md#in-published-apps).
- Signed v3 copies record the exact app points required by an installation point. Operators can [restore one app](https://github.com/danibram/konae/blob/main/docs/operate.md#restore-one-app-from-a-split-v3-copy) while the Kernel is stopped. A copy can capture a dormant app without opening its SQLite stores.

### Changed

- **Upgrading S3 installations.** Stop older Kernels before upgrading and keep the volume's `kernel.lock`. A replacement volume must wait for active app leases to expire or be released before it can write. See [upgrade instructions](https://github.com/danibram/konae/blob/main/docs/operate.md#upgrade-app-head-ownership).
- With `KONAE_STORAGE_*`, the Kernel routes requests from the installation catalog and opens each app's four SQLite stores on demand. The first request after sleep needs S3 to verify the confirmed state. Protected reads reuse that verification for five seconds by default. Set `KONAE_STORAGE_REVALIDATE_SECONDS` to change this window.
- After 60 seconds without work, the Kernel releases idle SQLite connections and Function resources. Set `KONAE_APP_IDLE_SECONDS=0` to disable the sweep. Disk-only installations keep their app folders intact.
- S3 installations can reuse verified SQLite images and download just the missing WAL segments. `KONAE_STORAGE_CACHE_BYTES` defaults to 20 GiB across closed databases. Set it to `0` to keep no idle images. Active databases, uploads, builds and quarantine need additional space.
- StarlingMonkey Functions prepare faster and produce smaller native components. The Kernel rebuilds cached components after upgrade and uses up to four compiler threads per job. Native traps lose Wasm instruction offsets. JavaScript errors retain their messages and portable stack frames.
- Functions spend less time calling Server Actions and encoding responses. Wasm workers avoid extra copies of response bodies and WebCrypto inputs. Idle watchdogs sleep until needed. Linux workers can keep more memory resident between requests. Wasmtime clears the pages before reuse and each request gets a fresh instance. See the [HTTP comparison with Next.js](https://github.com/danibram/konae/blob/main/docs/architecture/functions-next-comparison.md).
- The English and Spanish home pages use the Pasaje logo and layout. The sample app is ready to try immediately, and the SQL demo loads as you approach it.

### Fixed

- With [single-app S3 recovery](https://github.com/danibram/konae/blob/main/docs/app-recovery.md), owner MCP checks write restrictions even when the installation catalog is off. Scheduled Actions and crons only update catalog deadlines on installations that use the catalog.
- A restored app no longer inherits the temporary maintenance hold from an import. Interrupted cache eviction no longer prevents the Kernel from reopening an app.
- New apps include the base styles for buttons, fields and cards. Their stylesheets use system fonts and work offline.
- A normal wake preserves app sessions. Historical recovery invalidates credentials in the restored scope. Owner tools resolve the authorized app before opening it, and deletion drains admitted work before removing its stores.
- Scheduled SQL mutations record the slot with the business change so recovery can reconcile Usage without repeating that mutation. The Gate and Kernel reserve `__konae_schedule_slots` for these receipts.

## [0.18.2] - 2026-12-10

### Changed

- Durable SQLite S3 leases run on a shared 4-worker pool with staggered heartbeats and a shared S3 client per bucket configuration instead of one OS thread, Tokio runtime, and S3 client per database.
- Operators can set `KONAE_STORAGE_LEASE_SECONDS` (15–300, default 15) to tune S3 lease duration and renewal frequency.
- The mail worker checks for pending jobs and notice receipts read-only before opening a write connection, and external write guards reuse fresh leases instead of forcing a head GET on every open.

### Fixed

- S3-backed databases whose lease expires during a prolonged S3 outage suspend traffic safely and reclaim their unchanged S3 head automatically with `If-Match` once S3 recovers, while still stopping permanently if another Kernel takes over.

## [0.18.1] - 2026-12-10

### Changed

- S3-backed installations skip per-read head checks while the local SQLite lease stays more than two seconds from expiry, claim the S3 head directly at process startup instead of waiting out the previous lease, and rely on half-life conditional renewal to detect a second Kernel. [ADR-0018](docs/adr/0018-s3-holds-the-confirmed-sqlite-history.md)
- Functions reserve worker slots in arrival order, cap concurrent mutating Functions per Deployment so reads keep worker headroom under write load, reuse local SQLite and session connections safely (preserving SQLite counter parity), and pin verified published manifests per release.
- StarlingMonkey Functions avoid eager request and response streams and per-request adapter regexes, and finish `Content-Length` POST bodies in a single IPC chunk.
- Usage records are written 20 ms after the last one, or 250 ms after the first, whichever comes first. A clean stop drains them. A crash can lose the records not yet written.
- Both Function runners drop vendored `wasmtime` and `deno_crypto` forks in favor of `CustomCodeMemory` + `mmap` and a shared `konae-functions-executor` WebCrypto module.

### Fixed

- Transient S3 errors or slow responses during durable SQLite lease renewal or verification no longer poison the database permanently or stop its maintainer silently. `s3_client` sets standard retries and socket timeouts, head calls are bounded per attempt, uncertain renewals reconcile against S3 (still fencing immediately when another Kernel replaces the head), and the maintainer retries and logs transient failures, recoveries, and lease losses.
- Background Calls and Notify workers hold the installation copy-operations read lock while writing so scheduled copies do not collide with in-flight background writes.
- StarlingMonkey Wasm workers disable `wasmtime` CoW memfd under `RLIMIT_FSIZE=0`.

## [0.18.0] - 2026-12-07

### Added

- Build pages and Functions in a disposable Linux environment with `konae build` or the installation's managed build service. Stream build output in the editor and CLI, and read it by cursor over MCP. [Build and review](docs/cli.md#build)
- Review the built pages and Functions together, then publish the same artifacts by reference. Declared v2 recipes can produce both output trees. [Build contract](docs/adr/0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md#managed-builds)

### Fixed

- A stale CLI folder cannot overwrite a newer editor draft. Clean folders can pull newer sources even when the previous build stored only the directories needed for transport.
- Cancelling before a build activates preserves the last usable generation. Local development preserves owner-authored scripts and recognizes wrappers generated by earlier Konae versions.
- Scheduled copies on S3-backed installations resume writes before verifying SQLite leases. Slow S3 responses no longer consume the writer pause, and both destinations still require a verified snapshot.

## [0.17.1] - 2026-12-07

### Changed

- The Kernel reuses validated Server Actions across requests to the same Function release. Apps with large Actions programs spend less time preparing each request.

## [0.17.0] - 2026-12-06

### Added

- Operators can place existing Files objects under named keys inside a Deployment's S3 prefix. The migration verifies both copies byte for byte and preserves the file IDs, URLs and access rules. [Operator guide](docs/operate.md#put-existing-files-under-named-s3-keys)

### Fixed

- An installation can recover a 0.15 app cut after upgrading to a Kernel with OCR and Search. Recovery verifies the recorded permissions with the original module set and requires any newly available module outside that set to be absent from the saved settings and disabled. A warm restart also preserves the published build when the saved settings predate those modules.

## [0.16.0] - 2026-12-05

### Added

- TypeScript Functions can compose Files, OCR, document rendering and Server Actions through typed clients. HTTP Functions can declare typed browser inputs and responses.
- File Intake can invoke Functions on arrival and receive attachments from configured IMAP accounts. Files destinations can resolve upload folders and read access through app queries.
- Apps can receive whole email messages through SMTP or an authenticated webhook. A scheduled Function receives the envelope and can open attachments belonging to that delivery. A device FTPS destination can also feed an Intake Function.
- Apps can declare SQLite FTS5 indexes in `app/search.json` and query them from Server Actions. The editor can configure and preview the indexes. The [Fieldnotes example](examples/fts5-notes/) resets to four searchable Markdown samples every hour.

### Changed

- The CLI distinguishes the standard Capsule build from app-defined build scripts. The editor can export a custom build draft with its sources for local compilation.
- OCR and Typst use a shared processing interface. Installations can run OCR in a separate container.

### Fixed

- Local development waits for the app HTTP listener when SMTP starts first.
- The editor and Kernel check the same Intake declaration and OCR module dependencies. Intake jobs use the release that accepted the delivery. Both Function runners use the same module clients.
- Published app imports preserve Files destination policies. Copies retain the rollback database recorded with a source backup. Public app folders can omit account settings.

## [0.15.0] - 2026-12-02

### Changed

- **gardening.** Organize the Kernel and editor around the Konae domains that own each decision, and document where to find their code and tests. Put the rules that used to need explanatory comments into APIs, types, and tests.

### Fixed

- Recover interrupted local imports before serving an app. A failed import restores the previous publication and data, including existing sessions and files, and preserves maintenance set by the owner.
- Recover the result of a publication by plan ID after a lost response. The CLI uses the confirmed receipt to save the source revision without reapplying the release.
- Wait for a new Project to be saved before opening it. The list shows the save in progress and retains the Describe draft if confirmation fails.
- Download Project sources in parallel and let owners return to Projects while files load.
- Keep Preview and Describe usable when a long diagnostic appears. Preview accepts HTML-only apps and clears the previous app when a different Project fails to build.

### Removed

- S3 File Store now uses bucket-root keys only. If `files-store.json` still records `files/`, migrate with v0.14.4 before upgrading. [Upgrade file keys](./docs/operate.md#file-bytes-in-a-bucket)

## [0.14.4] - 2026-12-02

### Changed

- `files-migrate --to s3` verifies the indexed files before switching a bucket that used `files/`. [Upgrade file keys](./docs/operate.md#file-bytes-in-a-bucket)

### Fixed

- Owner OAuth uses the installation database in both S3 recovery modes. It waits for concurrent database operations and returns a token after confirming that the code was consumed.
- Scheduled copies run as soon as a new S3 installation starts. After recovery, they include saved import backups and download them within the copy's staging budget.
- `files-reconcile` checks which S3 objects Konae wrote before removing orphaned files.
- S3 recovery finishes a publication interrupted after the app cut and returns the original receipt on retry.
- A first publication keeps inferred App MCP and FTPS Member module settings after restart.

## [0.14.3] - 2026-12-01

### Changed

- S3 uploads use `<app id>/<file id>` at the bucket root. The local store marker checks the bucket identity. [Upgrade file keys](./docs/operate.md#file-bytes-in-a-bucket)

### Fixed

- Owner OAuth reads and writes use the installation database coordinator. A code is consumed once and its token is returned after the transaction confirms.
- Scheduled copies recover saved import backups from S3 before staging them, including on the first start with an empty volume.

## [0.14.2] - 2026-12-01

### Fixed

- Owners can exchange an OAuth code and publish through the CLI when the installation stores its confirmed database in S3.

## [0.14.1] - 2026-12-01

### Fixed

- Enabling installation storage in S3 keeps existing live uploads under `files/` in the same bucket. Installations already enrolled with files at the bucket root keep their recorded prefix. [Installation storage in S3](./docs/operate.md#installation-storage-in-s3)

## [0.14.0] - 2026-12-01

### Added

- An installation can keep its confirmed state, saved drafts, published sources, uploaded files and scheduled copies in one S3 bucket. After disk loss, either server binary can recover the latest confirmed point and rebuild missing artifacts from the published sources. [Installation storage in S3](./docs/operate.md#installation-storage-in-s3)
- Operators can convert legacy single-app recovery, confirm installation configuration edits, and restore an earlier copy into existing S3 repositories. [Operate an installation](./docs/operate.md#installation-storage-in-s3)
- Apps declare FTP / FTPS destinations in `app/ftp.json`. The operator configures the shared listener in `$KONAE_DATA_DIR/ftp.json`. A destination can accept plain FTP with `transport: "plain-allowed"` when the listener enables `allowPlainFtp`. TLS remains the default. Connection details show the destination policy and available transports. [Receive files over FTP or FTPS](./docs/ftps.md)

### Changed

- Both server binaries consolidate internal installation records into `konae.sqlite` at startup. The migration keeps the original databases. Later writes go to the consolidated database. [Upgrade the internal database](./docs/operate.md#upgrade-the-internal-database)
- Concurrent SQL mutations in the same S3-protected app can share a publication, reducing wait time under load. Each Server Action still succeeds only after S3 confirms its commit. [How protected writes are confirmed](./docs/operate.md#how-protected-writes-are-confirmed)
- App destinations use `app/ftp.json`, and the installation listener uses `$KONAE_DATA_DIR/ftp.json`. When upgrading from 0.13.0, rename the existing settings files to `ftp.json` before publishing the app or restarting the listener.
- App operator commands require the serving Kernel to be stopped. New S3 app recovery points preserve the published sources, and the replacement Kernel needs a rebuilt publication before serving its page and Functions. [Operate a Kernel](./docs/operate.md#the-kernel-binary-on-its-own) · [Rebuild a recovered publication](./docs/operate.md#rebuild-a-recovered-publication)

### Fixed

- The rebuild command accepts a recovered app with matching legacy S3 durability settings. It validates the build against the confirmed publication before restoring the page and Functions.
- S3-protected File Intake can initialize and commit an upload while other requests read the app. Its writes wait for active readers before entering the durable writer queue.
- TLS-required destinations and legacy credentials require encryption for authentication and data transfers, including after PASV or EPSV. `PROT C` cannot downgrade those sessions.
- App imports preserve the published FTP destination declaration and each destination's transport policy.

## [0.13.0] - 2026-11-30

### Added

- Apps can handle HTTP GET and POST with experimental TypeScript or JavaScript Server Functions. The Kernel checks the caller and limits each handler to its declared Server Actions. It streams request bodies up to 100 MB. [Server functions](./docs/functions.md#add-a-function)
- Each server function request runs in a fresh JavaScript instance that the runner drops as soon as it responds. Durable state lives only in the app's SQLite. [Server functions](./docs/functions.md#identity-actions-and-request-rules)
- Apps can declare cron jobs in `app/crons.json` with five-field UTC expressions. Publishing enables Functions and the Actions the jobs use. The app export carries the schedules, App settings lists published cron jobs, and `konae test schedule cron:<id>` runs a job on a local Kernel. [Cron jobs](./docs/functions.md#run-a-function-on-a-cron-schedule)
- Exported apps with server functions can start on a matching Kernel image under Docker's default security profile. The app folder carries the published bundles, accounts, data, and rules. The destination prepares the bundles in its own cache. [Server functions](./docs/functions.md)
- The `konae:actions` helper types each function's named Server Actions from its allowlist and Action Contract. Both runners support request-scoped timers and Web Crypto, and the builders include a documented subset of Node.js modules.
- Function timing includes individual Server Actions. `konae events` shows local function traces, and operators can send sampled traces to an OTLP/HTTP collector.
- Function traces show how long a request waits for a worker, the blocking pool, and SQLite resources. The [reference workload](./spikes/functions-next/README.md) runs the same synthetic reads, writes, and uploads in Konae and Next.js.
- App exports carry pending Calls and notice intents alongside their database rows. The destination can resume them after import. [Export and import](./docs/reference/export-and-import.md)
- Usage shows daily Function calls and successful Server Actions by name. Function counts start after the Kernel update and survive pruning of the latency samples. [Usage and Signals](./docs/reference/usage-and-signals.md)
- Server Actions can issue private PDFs with Documents. The Kernel runs up to two local Typst renders at once, with one per app. An export carries the PDF and the app's download rule. [Documents](./docs/documents.md)
- Apps can publish selected authenticated query Actions to external MCP clients with app-scoped OAuth grants. [App MCP tools](./docs/mcp-app-tools.md)
- File intake stores immutable versions from declared sources and resumes their pending consumers after a restart or import. [File intake](./docs/file-intake.md)
- Apps can publish upload-only FTPS destinations. Members can request a one-use credential to upload a file only they can read. Project owners can issue, rotate, or revoke credentials for devices that upload regularly. [FTPS](./docs/ftps.md)
- Operators can send installation copies to a dedicated S3 bucket with separate credentials while keeping active files on disk. [File storage and copies](./docs/operate.md#file-bytes-in-a-bucket)
- Operators can protect one published app per Kernel with an encrypted S3 repository. A replacement Kernel can recover its latest confirmed rows, published code, accounts, permissions, and files on an empty volume. [Recover a published app from S3](./docs/app-recovery.md)

### Changed

- Apps protected by S3 can issue PDFs, receive File Intake deliveries, and accept FTPS uploads. The Kernel confirms file bytes and their database records together before returning success. [App recovery](./docs/app-recovery.md)
- Protected Server Action queries and GET Functions read local SQLite and check the S3 head once before responding. Responses ready together can share that check. [App recovery](./docs/app-recovery.md)
- Browser uploads use one request to open a transfer and one PUT with disk or S3 storage. Apps protected by S3 recovery reuse previously confirmed file blocks when publishing the next recovery point. [File uploads](./docs/guides/upload-files.md) · [App recovery](./docs/app-recovery.md)
- StarlingMonkey now serves server functions by default. Installations can select deno_core with `KONAE_FUNCTIONS_RUNNER_KIND=deno`.
- StarlingMonkey workers keep each function's component mapped from its native file, within the worker's memory limit, and the Kernel verifies prepared files once per release. On Linux arm64, alternating between two functions fell from 38.6 ms to 17.5 ms at p50 and a cold request from 141 ms to 35 ms. The native cache recompiles once after the upgrade because Linux now uses copy-on-write memory images. `KONAE_FUNCTIONS_WASM_CACHE` must allow executable mappings: on Linux the Kernel refuses a cache on a `noexec` file system when it prepares or runs a function.
- Server Actions and HTTP routes check app sessions on worker threads with read-only SQLite connections. HTTP routes use the same approach for API keys. Requests without a session token skip the session lookup.
- Usage groups counters for up to 2 ms before writing them in the background. A mutation that declares a Signal still waits for confirmation that the Signal was written.
- Mutations commit notice intentions with their row changes. Operators moving legacy Calls can rehearse the offline migration and rollback before upgrading the installation. [Queue migration](./docs/architecture.md#migrating-the-legacy-queues)

### Fixed

- Imports wait for runtime credential checks and Usage operations before replacing their SQLite files.
- The Kernel bundles SQLite 3.51.3, which fixes the WAL reset race.
- Static responses keep the body and ETag on the same revision while publishing or rolling back.
- App imports check the file quota across modules and retain owner-only access for personal FTPS files. Installation copies include private Documents and File intake blobs, even when the app has no Files index. [Export and import](./docs/reference/export-and-import.md)
- Usage counts the first outcome of each durable notice and recipient. Retries and later delivery updates do not add another count.
- The CLI and exported app builds check the TypeScript entries declared by Functions and the files they import, including in folders without a `tsconfig.json`.
- A temporary HTTP upload computes its checksum as it writes and holds the transfer lock until completion. Concurrent requests cannot both complete the same transfer.

## [0.12.1] - 2026-11-19

This release brings the Konae site into the repository: the home, the docs, `llms.txt` and the legal pages as one app.

### Changed

- The home, the docs, `llms.txt` and the privacy and terms pages are one app, `examples/site`, which answers konae.es as its custom domain: the docs at `/docs/`, `llms.txt` at the root and the legal pages at `/politica-de-privacidad` and `/terminos-y-condiciones`. `examples/home`, `examples/docs-site` and the two legal apps are gone. The operator docs describe an installation whose apps live on a domain of their own, as konae.app does beside konae.es.

## [0.12.0] - 2026-11-19

This release lets the build agent test its preview and edit JSON in one checked step, and gives the pages the Kernel answers on an app's address the design system.

### Added

- The build agent can run `preview_test` against its current scratch files. It fills fields, clicks buttons, checks text and calls named actions as a preview actor on copied test rows. Results identify the source revision, action inputs and outputs, handled failures and viewport overflow. The test discards its writes and does not replace checks on a Kernel.
- The agent's `edit_json` tool changes JSON Pointer paths together. It requires matching prior values for replacements and removals, and writes nothing when a change fails.

### Changed

- The pages the Kernel answers on an app's address (sign-in, password recovery, invitation, Google sign-in, entry, maintenance and not found) use the design system: its colors in light and dark, its two fonts and its card, field, button and alert styles. The sign-in page names the app above the form instead of saying "Sign in to this app". Its Google button carries Google's logo and sits above the form, apart from it. The Kernel serves the fonts at `/_konae/fonts/` on every app's address.

## [0.11.0] - 2026-11-18

This release adds per-app modules, shareable pages backed by app data, and a browser-local editor. It also adds staged Pi Durable conversations and a new optional installation backup format.

### Added

- App settings and the owner MCP can turn modules on and configure them per app. The available switches are search listing, app accounts, file storage, data and actions, HTTP routes and outbound calls.
- Public apps can opt in to indexing with the `seo` module. Konae generates canonical URLs, robots rules, sitemaps and social previews from the pages the app serves. The home and docs include page titles and share images.
- A page action can serve a URL such as `/posts/:slug` and use a row for its title and description. Apps can supply a bounded query that lists their published URLs for the sitemap.
- Owners can read and change the contact email per app. Settings writes can check the value the owner last read, so an older form cannot overwrite a later edit.
- Open `/local` to describe, check, preview and apply an app with a provider key saved in the browser. Signed-in owners can attach a copy of a local conversation to a saved Project.
- Builds with Pi Durable staging enabled let an owner read or download conversation history without a provider key, continue from another browser with its own key, and restore a checkpoint as a proposal. Apply runs a fresh Validation Gate, Build and Preview. History stays owner-only and outside app exports. The release image uses the legacy agent by default.
- Operators can inventory installation storage and rehearse restores in isolation. Copies capture a consistent point across SQLite databases, drafts, uploaded files and queued work, including the app's internal backups.
- Optional v3 copy destinations store encrypted, authenticated blocks for SQLite and files in a directory or S3. Existing destinations continue to write the compatible formats. Operators can rehearse a rollback while keeping both formats.
- `bun run dev:local` signs in a generated development owner and opens Projects on loopback. Set `KONAE_DEV_AUTO_LOGIN=0` to exercise manual sign-in.

### Changed

- On first startup after an upgrade, Konae records module settings for existing apps from their published release and existing app state. Private apps retain sign-in, and apps with uploaded files retain file storage and their published file access policy. Search listing starts off.
- With data and actions off, static apps can publish without `actions.json`, `schema.sql` or a database. An export with no database requires a Kernel that supports optional databases to import it.
- Owner MCP clients use `modules_read` and `module_set` with `module: "auth"` to manage signup policy and sign-in methods. This replaces `signup_policy_set`, `sign_in_methods_read` and `sign_in_methods_set`.
- HTTP routes and outbound calls require data and actions. Files API keys require file storage, and route API keys require HTTP routes and data and actions.
- Konae adds `noindex` to app pages by default and keeps sign-in and other system pages out of search.

### Fixed

- Installation copies verify indexed blobs and all referenced destination bytes before publishing. The writer checks the 4 MiB limit after signing the manifest. Health preserves the last complete point per target across restarts and reports its age and the last verified restore.
- Upgrades retain owner projects and app sessions from older database layouts.
- App settings keeps the selected tab when the dialog remounts.
- Concurrent initialization of the Usage database no longer interrupts a scheduled run with a SQLite lock error.

## [0.10.0] - 2026-11-17

### Changed

- Installation copies are incremental. A directory copy hard-links each file that did not change since the previous copy, so every copy folder stays complete while unchanged bytes take disk space once. An S3 copy uploads only changed files, and its version 2 manifest names the earlier copy that holds each unchanged object. Pruning keeps every object a retained manifest names. A copy skips reading a file blob from the file store when its size and modification time match the previous copy. Restore reads version 1 and version 2 copies. An installation that holds version 2 copies needs 0.10.0 or later to restore and prune them.
- The installation home is redesigned. The hero shows the editor building an example app, then the page covers how an app is made, what every app has, the move to another server, the example apps, the developer paths and the questions people ask before asking for an invitation. Layouts name their columns at each width, and the Spanish and English texts are written together.
- The agent loads SDK references by module instead of carrying the full reference in every prompt. Its workflow checks optional inputs through the form, action bindings and SQL, and asks for interaction tests before reporting a flow as verified. A schema transformation reference documents how to preserve values through a rename.
- App administrator changes resolve the exact email through `app_users_list`, use the stable account ID and read the role back after confirmation. Editable display names do not identify accounts, and the owner can request the change in chat without writing SQL.

### Fixed

- `preview_errors` builds and loads the current scratch files instead of reporting errors from the previously applied preview. Failed candidate checks reach the model and chat as failed tool results with their evidence.
- The Validation Gate and Kernel accept totals wrapped in `COALESCE` or `IFNULL` with constant fallbacks while continuing to require a LIMIT for row queries. They report multiple invalid action names together.
- Older identity databases gain the missing `app_sessions.entered_by` column without losing accounts or sessions. Older Konae stores gain the missing project source metadata so the editor can open saved projects.

## [0.9.0] - 2026-11-16

### Added

- `konae dev` runs in Kernel test mode on loopback. It captures outbound calls, keeps email in a separate local mailbox, uses local files, pauses schedules, and refuses Google sign-in and external browser connections.
- `konae test status`, `calls`, `reply`, `schedule` and `scenario` inspect and control local test runs. The events page exposes those controls through an owner token. Captured calls retain retry timing and response numbers, and interrupted continuations do not replay.
- `konae pull --data-only` refreshes the published data snapshot while keeping local sources. `dev --reset` verifies the snapshot components, backs up local data and queues, and restores them if the reset fails. Reset and test controls cannot mutate local state at the same time.
- `konae rehearse` builds the current sources and checks them against an isolated copy of the verified pull snapshot. `konae publish --plan` reports the production schema plan without applying it or creating a remote project.
- Optional `app/schema-transforms.json` records an append-only chain of bounded SQLite transitions. Planning reports affected rows; applying checks fingerprints, actions and constraints in one transaction. The journal travels with the database through export, import and restore. `konae schema fingerprint` reads the source schema or local database without starting an app.
- Guides for [local rehearsal](./docs/guides/rehearse-locally.md) and [schema transformations](./docs/guides/schema-transformations.md) document the development and publication workflow.

### Fixed

- Schema confirmations include reported loss counts and transformation definitions and row counts, so changed production counts require a new confirmation.
- Test-mode restarts apply schema and transformation edits even when the built browser files have not changed. Publishing preserves transformed rows and their journal when it swaps the staged database.
- Local shutdown waits for an active reload before releasing its lifecycle lock and stops the final Kernel process.

### Changed

- The editor and folder workflow use the same editable `app/` files, including binary assets. Sources and Build Artifacts travel in separate uploads and use separate limits. Existing folder apps open in the editor without source metadata sidecars.
- `konae pull` downloads sources, `dist/`, settings and published data. It stages incoming sources when local edits differ, scopes observed revisions to one installation and project, and blocks `push` until `dev --reset` imports pulled data.
- Publishing checks the observed source revision at planning and apply. A source save after planning makes the release stale.
- The project list loads metadata without source payloads. Opening a project loads its files, and source edits send deltas when possible. A full-document departure cancels known reads, with unknown transfers expiring after one hour if the browser cannot complete cancellation.
- The editor preview shows proposals before Apply and isolates candidate rows, files and actor state. Static saved public assets work in Preview; fetches of local saved assets and runtime-created local asset URLs require `konae dev` or a Deployment. Fetches to other origins still work in the CSP-free preview.
- The compiled `konae` CLI uses the shared local builder and downloads a matching Kernel after checking its checksum. Only macOS arm64 has been verified; its CLI binary requires macOS 13.0.
- Owner MCP requests for Deployment operations now require `projectId` instead of `deploymentId`. The `signup_policy_read` and `usage_read` tools are removed; `project_inspect` returns Signup Policy, and `usage_summary` returns daily Usage under its `usage` field. Successful `release_apply` consumes its release uploads and retries receipt cleanup after a fault. Runtime tools and the SDK remain unchanged.


## [0.8.0] - 2026-11-14

This release carries the Kamynando rollout fixes and the security fixes for import, restore and access revocation that were not in 0.7.0, and the three fixes from the review of 0.7.0.

### Added

- `konae login --browser` signs the owner in through the browser with OAuth and PKCE on a loopback port and saves a 24-hour credential without a password. OAuth clients that redirect to `127.0.0.1` or `localhost` get 24-hour tokens and may ask for `export_data`, and the consent page says how long the token lasts.
- `konae secret set <name> [--use route|call|google]` reads the value from stdin and reads the name back. `konae secret list` prints names and uses, never values.
- `konae push` replaces the published app's data with the folder's `data/` through `project_import`. It checks the installation's file limits before sending anything, runs the import in maintenance after a backup, and refuses without `--yes`.
- `release_plan` and `konae publish` name the generated hostname before a first release fixes it. `konae hostname` shows it or moves it, and the old name answers with a 308 to the new one.

### Changed

- Owner transfers over MCP move in 4 MiB blocks, so a release takes a few `transfer_write` calls instead of dozens. The proxy in front of `/mcp` must accept bodies of about 5.4 MiB.
- A release build minifies, from the `build.mjs` new app folders get, from `konae build`'s own bundler and from the editor's Deploy alike; `konae dev` and the editor preview build readable. The new `build.mjs` also type-checks `app/src/` against `actions.d.ts`. `src/main.tsx` is an entry in every build.
- With `KONAE_MAIL_TRANSPORT=development`, invitations answer `delivery: "local-mailbox"` and their `acceptUrl` once. A Kernel serving over https with that transport warns at startup.
- The `rules` topic no longer asks for `transfer_status` after each block or for a second `release_plan`.

### Fixed

- The editor's sentence for an action says it reads or changes only the caller's own rows only when the SQL proves it. A named parameter (`:name`, `@name`, `$name`), or a filter on a name the SELECT list defines, made it claim that for a query that reads other people's rows.
- Exporting a published app, from the editor or from Projects, no longer builds the editor's draft, so a draft that does not build no longer keeps the app's accounts and rows from leaving.
- After a first deploy, inviting yourself no longer says the app opens when the Signup Policy refuses your address. The receipt names the rule, and on a development transport it hands over the link.
- The owner MCP says when a token expired and how to get a new one.
- A pending sign-in and the signup hint no longer mention an email the installation never sent, and a pending sign-in names a waiting invitation.
- The build and the Validation Gate refuse an app whose pages are all whole documents that load no script, since its entry would never run.
- A first publish holds its generated name against a concurrent move and never takes the installation's own host or the path host. A call from another app to a moved app's old name still reaches it.
- Saving a project's manifest takes up to 100 actions, as the Validation Gate and the Kernel do.
- `KONAE_URL` is documented as read by `konae login` only. Every other remote command talks to `--url` or the installation `login` saved.

### Security

- An import refuses virtual tables and a password hash column hidden under another case or as a generated column, and accepts a table row only when it reads as `CREATE TABLE` with a b-tree.
- An import replaces the incoming API key table with the Kernel's own, and revoking access matches table and column names in any case.
- A restore signs out sessions held in tables spelled in capitals.
- With `KONAE_COPY_SECRET` set, a restore from S3 without `--copy` takes the newest copy that is encrypted and signed with the secret, prints each copy it skips and why, and stops after 50 skipped copies or at the first copy it cannot read, so a copy planted in the bucket neither restores nor hides the genuine ones. A manifest over 4 MiB is refused.

## [0.7.0] - 2026-11-14

An installation that sets `KONAE_ADMIN_KEY` or a `KONAE_MAIL_LIMIT_*CREATOR*` name refuses to start on this version until it uses the new name with the same value.

### Changed

- The operator commands of `konae` that name an owner say `owner`. `owner-code-create`, `owner-code-list`, `owner-code-revoke`, `owner-account-suspend` and `owner-account-resume` were `creator-code-create`, `creator-code-list`, `creator-code-revoke`, `creator-account-suspend` and `creator-account-resume`, and `owner-suspend` was `creator-suspend`. An old name answers `creator-code-create is now owner-code-create.` and exits with an error.
- The server reads its setup key from `KONAE_SETUP_KEY`, the name `konae login` already read. `konae` refuses to start while `KONAE_ADMIN_KEY` is set and `KONAE_SETUP_KEY` is not.
- `KONAE_MAIL_LIMIT_OWNER_PER_DAY` and `KONAE_MAIL_LIMIT_NOTIFY_OWNER_PER_DAY` were `KONAE_MAIL_LIMIT_CREATOR_PER_DAY` and `KONAE_MAIL_LIMIT_NOTIFY_CREATOR_PER_DAY`. An installation that sets an old name is refused at startup with the new one.
- The messages of those commands, the owner admission refusals and the owner sign-in say "owner" where they said "creator". The docs section "Creator admission" is "Owner admission", and `docs/clerk-creator-access.md` is `docs/clerk-owner-access.md`.
- `konae dev` limits a file to 2 MiB as a Kernel does, and `KONAE_FILE_MAX_BYTES` raises it. The quota for all files stays at 1 TiB so `--reset` can import a published app's files.
- `--url` in the CLI's help is the installation URL, the editor's origin.
- The validation message for the Signup Policy in `konae.json` names `signupPolicy.mode`, as the file does.
- The reference of platform rules moves from `mcp.md` to `docs/reference/`, one page per topic. `/mcp-guide` answers with the list of those pages, so an old link lands on the list rather than on its section.
- A guide, Add a second owner, and the first-run pages name which binary each command belongs to, what the first `dev` compiles, how to get a model key, and the `konae tool` form of every owner tool the guides name.

### Added

#### Release and install

- A release attaches the `kernel` binary for macOS and Linux on arm64 and x64, with `SHA256SUMS`, and publishes `konae` and `konae-kernel` for `linux/amd64` and `linux/arm64`. `KONAE_KERNEL_BIN` runs a downloaded binary in `konae dev`, so `dev` needs no Rust.
- One `docker run` of the `konae` image starts an installation with the editor, with `KONAE_SETUP_KEY` and `KONAE_PUBLIC_ORIGIN` as its only settings. The README shows the line.

#### CLI

- `konae dev` invites `test@example.com` when the app's Signup Policy is not Open and the folder holds no account yet, and prints the invitation link ready to open.
- `konae login` asks for the email and the password on a terminal when `KONAE_EMAIL` or `KONAE_PASSWORD` is unset, with no echo for the password. Without a terminal it refuses as before.
- `konae domain` takes the Deployment's ID from the `konae.json` of `--dir`.
- `init` and `export` write `.env.example` with `KONAE_KERNEL_IMAGE` set to the Kernel version in `konae.json`, so a container needs only `cp .env.example .env` and `docker compose up -d`.
- A server command typed into the CLI, such as `owner-code-create`, answers where the server binary is instead of `Unknown command`.

#### Editor and owner page

- The Deploy dialog says when the editor holds other files than the published app runs, after edits in the editor or a `konae publish` from an exported folder, and that Deploy replaces them.
- The owner page issues a token of 1, 7 or 30 days.

#### Kernel

- A port already in use is refused with its number and how to pick another.

### Fixed

- After the first deploy of a private app with no accounts, the receipt says the owner has no account there and invites the owner's email in one click.
- An action's sentence in the editor and in Deploy states only what its SQL shows: a total returns one number, and a filter bound to the actor reads their own rows.
- Go to a refused statement leaves the caret at its end, so typing a LIMIT adds to the query.
- Back to Projects focuses the card of the app you left, and Projects exports a published app with its accounts and rows.

## [0.6.0] - 2026-11-13

The first release. It publishes two images for `linux/amd64`, `ghcr.io/danibram/konae:0.6.0` and `ghcr.io/danibram/konae-kernel:0.6.0`.

### Added

#### Release and install

- A version tag builds both images and opens the GitHub Release from this file. `bun run release:local` builds and pushes the same images from your machine.
- The `konae` image serves the editor on the editor host, such as `app.<domain>`, next to the owner's MCP and the apps. `KONAE_EDITOR_DIR` names the built editor, and an empty value turns it off.
- `KONAE_S3_BUCKET` names one private bucket for the installation, with `KONAE_S3_ENDPOINT` and the `KONAE_S3_*` key pair. File bytes go under `files/`, and with `KONAE_COPY_S3=1` copies and the revocation record go under `copies/`. Without a bucket, file bytes stay in the data directory. The Compose stack creates that bucket as `konae`.
- `files-migrate --to s3|local` moves file bytes between the data directory and the bucket, reads each one back by SHA-256 and switches the store only when all pass.

#### Addresses

- A first publish takes `<slug>.<host-suffix>` when that hostname is free. It takes `<slug>-<code>` when another Deployment holds the slug or the name is one of the installation's own hosts.
- `hostname_set` moves a Deployment to another generated hostname under the installation's suffix. The old name answers with a 308 redirect to the same path on the new one and stays reserved for the app, so email links and bookmarks keep working.

#### Owner sign-in and agents

- The editor and the server share one owner page, `/_konae/owner/login`, drawn with the design system in light and dark. It separates sign-in from creating an account, lists the commands that connect an agent, limits a token to chosen projects, and asks before it replaces or revokes one. A reset or confirmation link opens there.
- The OAuth consent page at `/oauth/authorize` names the client as unverified and says where the token goes, what each permission allows, for how long and what it cannot do. A browser that opens a consent link Konae cannot honour gets a page with the reason and a way back, and agents and scripts get JSON. Consent completes in Cursor and in Chrome.
- A project's More menu opens the owner account.
- `GET /_konae/owner/config` answers `editor`, `mailToFile` and, on a local installation that runs with the development key, `defaultSetupKey`.

#### Editor

- The editor opens a published app that has no editor files, such as one published from a folder or over MCP, on its database, its app accounts and what it did. **Open data and users** is on its card under Apps without editor files.
- The new-project dialog selects Private notes and labels every template Public or Private.
- The design system gallery and its docs show `BarList`, the bar chart Usage uses.

#### Files

- `manifest.fileAccess: "app-users"` shares every uploaded file with the signed-in users of that app. API keys cannot read those files, and the uploader still deletes. A path address treats such an app as an app with accounts.
- `miniapp.files.upload` sends the file in one `PUT /_konae/transfers/<id>` and returns the file's path as `url`. A refused upload fails with the Kernel's words and cancels its transfer. `miniapp.files.list` returns each file's path as `url` and reads no file bytes.
- `GET /_konae/files/<id>` answers with an ETag and `Cache-Control: private, no-cache`. A browser that holds the file gets 304 after the Kernel checks the caller, with no read from the store.
- `konae dev` allows 1 TiB per uploaded file and per app's uploaded files. `KONAE_FILE_MAX_BYTES` and `KONAE_FILES_QUOTA_BYTES` set lower limits.

#### Usage

- Usage shows each published app's storage by database, uploaded files, app accounts, Usage history, published pages and sources, with limits where they apply. Backups appear apart.
- Usage counts daily activity per signed-in app account, app opens and successful actions included. Anonymous visitors, and sessions where an owner entered as an app user, add no per-account activity. An export carries this history.
- Usage compares operations and storage across apps with bar charts. `usage_summary` and `usage_overview` give the account and storage figures over MCP.

#### CLI

- A folder fresh from `konae init` builds, runs under `konae dev` and publishes with no `npm install`. Once the folder has `node_modules`, `build`, `dev` and `publish` run its `npm run build`. The built-in bundler accepts `src/main.tsx` as the entry.
- `konae init`, the editor's Export and the Kernel write the same Kernel version into `konae.json`, the one in `package.json` and the Cargo workspace.

#### Examples

- `examples/home` is the page an installation answers on its bare domain, in English and Spanish.
- `examples/invitation` is a public app where a visitor asks for an invitation code. It refuses a repeated address and emails the owner for each request.
- `examples/politica-de-privacidad` and `examples/terminos-y-condiciones` are the installation's legal pages.
- `examples/docs-site` publishes the docs and draws their diagrams.

### Security

- An import builds the API keys table from the Kernel's own definition and a fixed column list. The Kernel rejects triggers and views in every imported SQLite component.
- A Deployment never takes the installation's editor or MCP host, by a first publish, a Deployment record, a custom domain or a hostname it held before.
- Queries, owner SQL, table browsing and notice rows stop at the 2 MiB result budget as the Kernel reads each column. An oversized notice result rolls back its mutation.
- SQLite has one memory ceiling for the process, `KONAE_SQLITE_HEAP_BYTES`. It defaults to half the available memory, Linux cgroup limits included, or 256 MiB when the memory size is unknown.
- Each Deployment runs at most four visitor action statements at once. A call that waits two seconds without a slot answers `rate-limited` with `Retry-After`.
- Password verification accepts only the 600,000-iteration hashes the Kernel writes and bounds their size before decoding. An import rejects any other hash.
- With `KONAE_COPY_SECRET` set, S3 copy manifests and revocation entries carry signatures. Restore refuses an unencrypted S3 copy and a manifest whose signature is missing or wrong, and an unsigned or altered revocation entry keeps the restored installation in maintenance.
- Template apps escape both quote characters in text and attributes. The build agent's instructions and an app folder's `AGENTS.md` require escaping untrusted output.

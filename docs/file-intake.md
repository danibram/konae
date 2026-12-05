# File intake

File intake stores each new version of a file that arrives from a declared source. A consumer can record the version with a mutation or process it with a TypeScript Function.

Pick File intake when a source, such as a camera, sends new versions of the same path and each new version must become a row exactly once, even after a crash or a retry. A person on the app's page uses Files, and a device that only speaks FTP uses an [FTP destination that allows unencrypted transfers](./ftps.md#declare-destinations). [What Konae offers](./what-konae-offers.md#get-files-into-the-app) compares the three.

The Kernel stores each accepted version in the app's shared blob store. File intake works with the Files, Functions and Calls modules turned off. It adds no `miniapp.files` SDK method, and it defines no transport or network listener. This page describes version 1 of the declaration.

## Declare a source and consumer

1. **Turn on the modules.** Turn on `actions`, then `file-intake`. [Turn on an app module](./guides/manage-modules.md#turn-on-an-app-module) shows how.
2. **Save the declaration.** Save it as `app/file-intake.json` in an app folder, or `/workspace/file-intake.json` in the editor. Use the declared source ID when you configure a receiver.

    ```json
    {
      "version": 1,
      "sources": [
        {
          "id": "camera",
          "version": 1,
          "replay": "delivery-key-or-current-path-sha256"
        }
      ],
      "consumers": [
        {
          "id": "record-photo",
          "source": "camera",
          "action": "photos.accept",
          "input": {}
        }
      ]
    }
    ```

3. **Point the consumer at a mutation.** An `action` consumer names a mutation in `actions.json` that runs only SQL, here `photos.accept`. At run time, the Kernel adds `versionId`, `sourceId`, `path`, `sha256` and `size` to its inputs.

### Declaration rules

- Each consumer declares one target, either `action` or `function`.
- The Gate and the Kernel refuse a consumer action with `guard`, `issue`, `notify` or `signal`.
- A consumer's fixed `input` object may set only fields that the action declares.
- The action cannot read the blob or the host filesystem. It can update app rows through its declared SQL statement.
- Source and consumer IDs use ASCII letters, digits, `_` and `-`.
- Source version 1 is the only supported declaration version. Each source supports the `delivery-key-or-current-path-sha256` replay rule.

## Process a version with a Function

Turn on `functions`, then declare a Function with `access: "scheduled"` in `functions.json`. List the Server Actions the handler may call. In `file-intake.json`, point a consumer at that Function.

```json
{
  "version": 1,
  "sources": [],
  "consumers": [
    { "id": "read-scan", "source": "ftps:scanner", "function": "readScan" }
  ]
}
```

In this example, `scanner` is a `device` destination in `ftp.json`. To process a file from a declared source such as a mailbox, set `source` to that source's ID and include it in `sources`.

The handler receives a POST. Its request body contains the accepted bytes. The URL query contains `versionId`, `sourceId`, `sourceVersion`, `path`, `sha256`, `size` and `acceptedAt` in Unix milliseconds. The request has no signed-in actor. Give an Action `access: "scheduled"` to reserve it for scheduled Functions, including Intake.

To scan the accepted file, turn on `files` and `ocr`, then add `"operations": ["ocr.scan"]` to the Function. See [Extract text from files](./guides/extract-text-from-files.md) for supported formats, limits, and adapter setup. The grant lets the handler pass the event's `versionId` to `ctx.ocr.scan`. The client returns `null` for any other ID. A Function with this grant cannot be a cron target. Scan before calling the first Action.

```ts
import type { FunctionContext } from "konae:functions";

export async function handle(request: Request, ctx: FunctionContext<"readScan">) {
  const versionId = new URL(request.url).searchParams.get("versionId");
  if (!versionId) return new Response(null, { status: 400 });
  const text = await ctx.ocr.scan(versionId);
  if (text === null) return new Response(null, { status: 422 });
  await ctx.actions.call("scans.record", { versionId, text });
  return new Response(null, { status: 204 });
}
```

The Kernel uses the installation's OCR adapter for this call. With a sidecar, the Kernel sends the authorized version over its private socket and receives text. Intake continues to own the queued delivery and its outcome. An unavailable sidecar can fail the existing single automatic Function attempt. Check the job outcome before sending another delivery. [Deploy OCR as a sidecar](./operate.md#deploy-ocr-as-a-sidecar).

## Accept bytes

1. **Prepare the app.** Run `konae dev --dir ./my-app` once, then stop the development server.
2. **Submit a test file.** Send a completed file with the local CLI.

    ```sh
    konae test --dir ./my-app intake camera --path incoming/photo.jpg --file /tmp/photo.jpg --delivery-key camera-00042
    ```

3. **Check the replay.** Run the command again with the same file, path and delivery key. The second response should have the same `versionId` and `created: false`.
4. **Run the consumers.** Start `konae dev` again to pick up any pending consumers.

## Check it worked

Verify each consumer's effect through an authorized query of the app rows.

## How a version is accepted

The local command, legacy FTPS adapter and email receiver share the same write path. The local command runs under the operator's OS account in Kernel test mode against the data that `konae dev` prepares. The FTPS adapter authenticates its credential and binds it to one Deployment and declared source before it passes the staged file. The email receiver uses the binding the operator configured. File intake rechecks the current Deployment and pinned source declaration under the app write lock.

With a delivery key, retries return the original version ID when source, key, path and SHA-256 match. Reusing a source key with another path or digest fails. Without a key, the Kernel compares the content hash with the current version at that source path.

- The same current bytes return the same version.
- Changed bytes create a new version.
- If an old payload arrives after a replacement, it becomes a new replacement version, because the old hash is no longer current.

The Kernel stages each blob under the shared app quota. Under the app write lock it checks replay and quota, then commits the immutable version, source-scoped delivery identity, current path and pending consumer rows together. The command reports success only after that commit. A crash before the commit can leave an unreferenced staged blob, which package export and quota ignore.

Each version is a durable intake event. For a direct Action consumer, the dispatcher commits the mutation, a unique `(version, consumer)` effect record and the completed job in one SQLite transaction. A retry after a crash either sees the complete effect or runs the rolled-back action again.

For a Function consumer, the Kernel saves the accepted release ID with the job. The dispatcher records the start, releases the app database lock and invokes the Function. The Kernel blocks the job if it cannot load that release as the active Deployment. The dispatcher records the outcome and HTTP status when it receives them.

The dispatcher starts pending jobs after a restart. Each Function job gets one automatic attempt. If the Kernel stops after the start has been recorded, it records the outcome as uncertain on recovery. A timeout can also leave an uncertain outcome. Check the app rows and any external effects before sending another delivery. Reusing the same delivery key returns the original version and job.

## Move and recover

Package export includes Intake versions, private blobs, jobs and their recorded outcomes. If a consumer has an active lease, retry the export after the attempt finishes. The exported database pauses pending Function jobs because the destination may lack the accepted release ID. Completed jobs keep their results. Import restores the blob references and wakes pending direct Action jobs.

## FTPS and File intake

New FTPS destinations use `app/ftp.json` and do not require the `file-intake` module. The legacy FTPS adapter can bind installation credentials to a published File intake source, and the operator binds it to the [listener](./ftps.md) only after the source is published. [Receive files over FTPS](./ftps.md) covers both paths.

## Receive email attachments

Publish the app with File intake on and a declared source for the mailbox. Give the installation a dedicated IMAP account or folder that it has permission to read. Install Python 3 with `ssl`, `imaplib` and `email` on a native Kernel host. Both Konae container images include Python.

Create `$KONAE_DATA_DIR/email-intake.json` as a regular file owned by the installation user with mode `0600`. Set `appId` to the published app ID and `sourceId` to its declared File intake source. Restart the Kernel after editing the file.

```json
{
  "version": 1,
  "pollSeconds": 30,
  "accounts": [
    {
      "id": "invoices",
      "appId": "my-app",
      "sourceId": "mail",
      "host": "imap.example.invalid",
      "username": "intake@example.invalid",
      "password": "<mailbox password or app password>"
    }
  ]
}
```

The receiver uses IMAP over implicit TLS with certificate and hostname verification. It authenticates with IMAP LOGIN. The `port` defaults to 993, and `mailbox` defaults to `INBOX`. The user name, password and mailbox use printable ASCII. You can configure up to 32 bindings and set `pollSeconds` from 10 to 3600. The Kernel waits that long after each pass through the accounts. Kernel test mode leaves the receiver off.

The receiver opens the folder read-only and fetches messages without changing flags or deleting mail. The first pass starts at the lowest UID in the folder. Each pass handles up to four messages per account, starting after the last confirmed UID. Each named MIME part or explicit attachment becomes a File intake version, including inline parts with a filename and attached messages. The path is `email/<mailbox-key>/<uid-validity>/<uid>/<part>-<filename>`. The mailbox key comes from the configured IMAP host, port, user name and folder.

The receiver downloads up to `maxMessageBytes` plus one byte per message to detect oversize messages. The limit defaults to 16 MiB and accepts values up to 64 MiB. A message may carry up to 64 attachments. Each attachment must fit the Kernel file-size limit, and the decoded attachments together must fit `maxMessageBytes`. File intake also applies the app quota. The Kernel logs the UID when it encounters a message or attachment it cannot accept and stops at that UID for the pass. Check that message and resolve the error before later messages can proceed.

The Kernel saves the cursor in the app database after File intake confirms every attachment in the message. Keep messages in the mailbox until the app confirms receipt. If the Kernel stops halfway through a message, the next pass fetches that UID again. File intake returns the same version IDs for attachments it already accepted and queues consumers only for new versions. If the server changes UIDVALIDITY, the Kernel starts at the lowest UID in the new generation. Mail retained across a generation change may arrive as new versions. The app folder carries the cursor and deliveries. Set up the private mailbox binding separately on the destination installation.

The loopback tests use a temporary TLS certificate and a MIME fixture. The Kernel test uses the same fixture and interrupts acceptance before all attachments and before the cursor commit.

```sh
python3 -B kernel-rs/kernel/src/file_intake/email/test_imap.py
cargo test --manifest-path kernel-rs/Cargo.toml -p kernel file_intake::email
```

## Read next

- [Receive files over FTPS](./ftps.md)
- [Upload files](./guides/upload-files.md)
- [Server Actions](./server-actions.md)
- [What Konae offers](./what-konae-offers.md#get-files-into-the-app)

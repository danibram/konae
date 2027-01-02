# File intake

File intake stores each new version of a file that arrives from a declared source. A consumer can record the version with a mutation or process it with a TypeScript Function.

Pick File intake when a source sends new versions of a path. Choose a direct Action for a SQL mutation that must commit exactly once per version and consumer. A Function that can call Actions gets one automatic run. Inspect an interrupted run before reprocessing. A [retained Files computation](#publish-markdown-without-a-session) can retry because the Kernel controls publication. Retrying the same delivery recovers the version without enqueuing a second attempt. A person on the app's page uses Files, and a device that only speaks FTP uses an [FTP destination that allows unencrypted transfers](./ftps.md#declare-destinations). [What Konae offers](./what-konae-offers.md#get-files-into-the-app) compares the three.

The Kernel stores each accepted version in the app's shared blob store. A direct Action on a declared source works with Files, Functions and Calls turned off. [Retained destinations](#record-a-file-saved-by-a-signed-in-function) also require Files, Auth and Functions. It adds no `miniapp.files` SDK method, and it defines no transport or network listener. This page describes version 1 of the declaration.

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

## Record a file saved by a signed-in Function

A consumer can subscribe to a destination in `files.json` that sets `retain` to true. Enable Files, Auth, Actions, Functions and File intake. Use a scheduled SQL mutation for the consumer.

```json
{
  "version": 1,
  "sources": [],
  "consumers": [
    { "id": "inbox", "source": "files:nas", "action": "nas.record" }
  ]
}
```

The signed-in Function calls `ctx.files.save` with `to: "nas"`, the destination inputs and a stable save key. The upload query decides the folder. The action receives the Files ID as `versionId`, the logical folder and name as `path`, and the usual `sourceId`, `sha256` and `size` fields. Files and Intake reference the same object. The inventory counts its bytes once. Downloads still use the destination read query. A direct upload, a previous file or a change to the declaration alone creates no event.

The index records a digest of the consumers and their SQL definitions. After publication the dispatcher checks for unregistered files and inserts versions and jobs together. Recovery uses the same ID after a restart. The digest travels with the app folder. Drain deliveries before changing consumers. If a digest differs before registration, republish the definitions that match every unregistered file. The Kernel checks each digest against the proposed release before allowing this recovery. Consumers already in SQLite keep their saved action definitions.

This path records metadata. The scheduled action cannot download files or create derivatives. A client can finish the work through a signed-in Function after the action records the delivery.

## Publish Markdown without a session

A retained Files consumer can ask a scheduled Function to compute a Markdown file. The Kernel saves the result and runs the listed mutations. For example, an inbox can create a document, add a revision and close the pending entry.

```json
{
  "version": 1,
  "sources": [],
  "consumers": [
    {
      "id": "transcribe",
      "source": "files:nas",
      "function": "extract",
      "publish": ["nas.add", "nas.revision", "nas.finish"]
    }
  ]
}
```

Declare the Function with scheduled access, an empty `actions` list and at most the `ocr.scan` operation. The request supplies the accepted bytes and version parameters. The actor has no user ID. OCR can read only this version. Return a successful JSON response with a nonempty `markdown` string of up to 200,000 UTF-8 bytes and a `fields` object. The whole response must fit in 512 KiB.

```ts
export async function handle(request, ctx) {
  const id = new URL(request.url).searchParams.get("versionId");
  const text = await ctx.ocr.scan(id, { language: "spa+eng" });
  return Response.json({ markdown: "# Scan\n\n" + (text || ""), fields: { transcript: text || null } });
}
```

List one to four distinct scheduled SQL mutations. Each receives only the fields it declares. The Kernel supplies `versionId`, `derivedId`, `ownerId`, `filename`, `sourceId`, `path`, `sha256` and `size`, overriding any matching response fields. The first statement must change exactly one row. Use a unique original ID or a conditional update to reject stale results. A failed statement rolls back every mutation, the effect record and the completion flag together.

The Kernel checks the release, active account, source digest, read rule and upload folder before processing and again before confirmation. It saves `<versionId>.md` with the original destination inputs and owner. This write bypasses event creation. A job-specific save key reuses the same bytes across retries and rejects a different result. A file can exist before SQL commits. Make the read rule require a committed revision for other readers.

A Files computation gets up to three attempts. Temporary failures such as HTTP 429 or 5xx schedule retries after 1.5 and 5 seconds. After a restart a leased computation with attempts left can run again. A release or access change blocks confirmation. For the uploader, `miniapp.files.list` includes `intakeStatus` on originals with Function jobs. It reports `processing`, `done`, `failed` or `blocked` and the highest attempt count. An exported package pauses unfinished Functions. Drain the queue before changing releases or moving a live installation.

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

From a Konae checkout, use the [byte counter example](../examples/byte-counter/README.md). Its `fixture` source and its FTPS device destination feed the same Function. The Function counts the bytes and calls a scheduled Action that records one row per version.

1. Run `konae dev --dir examples/byte-counter` once with the [runner, preparer and Wasm cache configured](./functions.md#add-a-function). Stop the server and keep the same environment for the following commands.
2. Stage three bytes and repeat the delivery.

    ```sh
    printf abc > /tmp/meter.txt
    konae test --dir examples/byte-counter intake fixture --path meter.txt --file /tmp/meter.txt --delivery-key meter-1
    konae test --dir examples/byte-counter intake fixture --path meter.txt --file /tmp/meter.txt --delivery-key meter-1
    ```

3. Check that the second receipt has the same `versionId` and `created: false`. Restart `konae dev`.

## Check it worked

Open the example app at the URL printed by the CLI. After the worker finishes, reload the page. A fresh app shows one delivery and three bytes. Its `receipts.summary` query reads the committed row.

## How a version is accepted

The local command, legacy FTPS adapter and email receiver share the same write path. The local command runs under the operator's OS account in Kernel test mode against the data that `konae dev` prepares. The FTPS adapter authenticates its credential and binds it to one Deployment and declared source before it passes the staged file. The email receiver uses the binding the operator configured. File intake rechecks the current Deployment and pinned source declaration under the app write lock.

With a delivery key, retries return the original version ID when source, key, path and SHA-256 match. Reusing a source key with another path or digest fails. Without a key, the Kernel compares the content hash with the current version at that source path.

- The same current bytes return the same version.
- Changed bytes create a new version.
- If an old payload arrives after a replacement, it becomes a new replacement version, because the old hash is no longer current.

The Kernel stages each blob under the shared app quota. Under the app write lock it checks replay and quota, then commits the immutable version, source-scoped delivery identity, current path and pending consumer rows together. The command reports success only after that commit. A crash before the commit can leave an unreferenced staged blob, which package export and quota ignore.

Each version is a durable intake event. For a direct Action consumer, the dispatcher commits the mutation, a unique `(version, consumer)` effect record and the completed job in one SQLite transaction. A retry after a crash either sees the complete effect or runs the rolled-back action again.

For a Function consumer, the Kernel saves the accepted release ID with the job. The dispatcher records the start, releases the app database lock and invokes the Function. The Kernel blocks the job if it cannot load that release as the active Deployment. The dispatcher records the outcome and HTTP status when it receives them.

The dispatcher retries a failed Action job after 5 seconds and doubles the wait each time, up to one hour. Other jobs of the app run in the meantime.

The dispatcher starts pending jobs after a restart. A [retained Files computation](#publish-markdown-without-a-session) can retry a temporary failure or an interrupted run for up to three attempts.

For other Function jobs, the dispatcher runs the handler once automatically. If the Function could not start because its queue was full or the accepted file could not be opened, the job waits and tries again, up to 20 times. If the Kernel stops after the start has been recorded, it records the outcome as uncertain on recovery. A timeout can also leave an uncertain outcome. Check the app rows and any external effects before sending another delivery. Reusing the same delivery key returns the original version and job.

## Move and recover

Package export includes Intake versions, private blobs, jobs and their recorded outcomes. Export and import reject retained Files deliveries that lack a matching Intake version. Wait for registration on the source and retry the export. If a consumer has an active lease, retry the export after the attempt finishes. The exported database pauses pending Function jobs because the destination may lack the accepted release ID. Completed jobs keep their results. Import restores the blob references and wakes pending direct Action jobs.

When you import a database without Files or restore a SQLite backup, Konae keeps the current Files index. The database must contain the Intake version for each retained delivery in that index. Otherwise, the dispatcher could run a completed Function again. Restore a package with the matching database and Files index together. If a delivery still awaits registration, Konae stops before creating the local backup for an import. Wait for registration and retry.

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

The mailbox receiver uses IMAP over implicit TLS with certificate and hostname verification. It authenticates with IMAP LOGIN. The `port` defaults to 993, and `mailbox` defaults to `INBOX`. The user name, password and mailbox use printable ASCII. You can configure up to 32 bindings and set `pollSeconds` from 10 to 3600. The Kernel waits that long after each pass through the accounts. Kernel test mode leaves IMAP polling off.

The receiver opens the folder read-only and fetches messages without changing flags or deleting mail. The first pass starts at the lowest UID in the folder. Each pass handles up to four messages per account, starting after the last confirmed UID. Each named MIME part or explicit attachment becomes a File intake version, including inline parts with a filename and attached messages. The path is `email/<mailbox-key>/<uid-validity>/<uid>/<part>-<filename>`. The mailbox key comes from the configured IMAP host, port, user name and folder.

The receiver downloads up to `maxMessageBytes` plus one byte per message to detect oversize messages. The limit defaults to 16 MiB and accepts values up to 64 MiB. A message may carry up to 64 attachments. Each attachment must fit the Kernel file-size limit, and the decoded attachments together must fit `maxMessageBytes`. File intake also applies the app quota. The Kernel logs the UID when it encounters a message or attachment it cannot accept and stops at that UID for the pass. Check that message and resolve the error before later messages can proceed.

The Kernel saves the cursor in the app database after File intake confirms every attachment in the message. A message without attachments advances the cursor without creating a version. Keep messages in the mailbox until the app confirms receipt. If the Kernel stops halfway through a message, the next pass fetches that UID again. File intake returns the same version IDs for attachments it already accepted and queues consumers only for new versions. If the server changes UIDVALIDITY, the Kernel starts at the lowest UID in the new generation. Mail retained across a generation change may arrive as new versions. A message that exceeds a limit or has invalid MIME is refused. The Kernel logs the reason and advances the cursor, so the message is not fetched again. The app folder carries the cursor and deliveries. Set up the private mailbox binding separately on the destination installation.

The loopback tests use a temporary TLS certificate and a MIME fixture. The Kernel test uses the same fixture and interrupts acceptance before all attachments and before the cursor commit.

```sh
python3 -B kernel-rs/kernel/src/file_intake/email/test_imap.py
cargo test --manifest-path kernel-rs/Cargo.toml -p kernel file_intake::email
```

## Receive email through a webhook

Publish the app with File intake on and a declared source. To run TypeScript for each attachment, point that source at a [Function consumer](#process-a-version-with-a-function).

Add a `webhooks` entry to the installation's private `$KONAE_DATA_DIR/email-intake.json`, with mode `0600`. Keep any existing `accounts` entries to continue polling those IMAP mailboxes. Generate a different token for each webhook with `openssl rand -hex 32`. Restart the Kernel after editing the file.

```json
{
  "version": 1,
  "webhooks": [
    {
      "id": "invoices",
      "appId": "my-app",
      "sourceId": "mail",
      "token": "<64 lowercase hexadecimal characters>",
      "maxMessageBytes": 8388608,
      "messagesPerMinute": 6
    }
  ]
}
```

Set `appId` to the published app ID and `sourceId` to the source ID in `app/file-intake.json`. Use a separate source for each webhook. This binding belongs to the installation. Configure it again when moving the app. Each installation accepts up to 32 webhook bindings.

Configure the receiving mail provider or gateway to accept mail for the chosen address and send the raw RFC822 message over HTTPS to `/_konae/email/inbound/invoices`. Send `Authorization: Bearer <token>` and `Content-Type: message/rfc822`. The binding routes the request to its app and source. Email headers have no authority over the destination.

For an attachment source without an `email` declaration, use the binding above. To test it with a message you control, set the shell variable `KONAE_EMAIL_WEBHOOK_TOKEN` to its token and run:

```sh
curl -fsS "https://konae.example.invalid/_konae/email/inbound/invoices" \
  -H "Authorization: Bearer $KONAE_EMAIL_WEBHOOK_TOKEN" \
  -H "Content-Type: message/rfc822" \
  --data-binary @message.eml
```

For a source declared with `email`, set `address` to the full recipient address on the webhook binding. Send the envelope addresses in `X-Konae-Mail-From` and `X-Konae-Mail-To`. For example, with `address` set to `invoices@inbox.example.net`, send the same message file with its envelope:

```sh
curl -fsS "https://konae.example.invalid/_konae/email/inbound/invoices" \
  -H "Authorization: Bearer $KONAE_EMAIL_WEBHOOK_TOKEN" \
  -H "Content-Type: message/rfc822" \
  -H "X-Konae-Mail-From: sender@example.net" \
  -H "X-Konae-Mail-To: invoices@inbox.example.net" \
  --data-binary @message.eml
```

A `200` then returns an `event` object with the accepted `versionId` and `created` flag. This enqueues one job per message. [Declare an email trigger](#declare-the-email-trigger-in-the-app) describes the Function contract.

For a legacy attachment source, a `200` response contains an `attachments` array with a `versionId` and `created` flag for each accepted attachment. A message without attachments returns an empty array. Intake enqueues consumers only for new versions. The response confirms receipt of the attachments. It does not report whether their consumers finished.

Keep the exact raw bytes until confirmation. After a timeout, `429`, or `503`, retry with backoff and honor `Retry-After` when present. For an email trigger, keep the same envelope and raw bytes. For a legacy source, each attachment is deduplicated by the raw message and its position. If a failure interrupted legacy acceptance, the repeat recovers the missing attachments. Changes to headers or body make a new message. For `401`, `403`, `413`, `415`, or `422`, correct the request or message before resending.

### Limit unwanted mail

Apply spam filtering and any sender restrictions at the receiving provider before it calls Konae. A valid webhook token lets the provider deliver messages from any sender. The Kernel treats message headers as untrusted content.

The Kernel checks the token before reading the body. It admits one upload per webhook and two per installation at a time. Rate limits refill continuously and allow a burst up to the configured per-webhook capacity, with a default of six messages per minute and a range of one to 30. The installation has a shared burst and refill limit of 30 per minute. Limits apply in memory and reset on restart. A reverse proxy can also limit requests that reach the Kernel, including attempts with invalid credentials.

The raw body defaults to an 8 MiB limit, configurable up to 16 MiB. The Kernel gives the upload and MIME parser 10 seconds each. It accepts up to eight attachments per message and applies the Kernel file-size limit to each attachment. For a source with `email`, the stored event must also fit that limit, including its metadata and attachments. File intake also enforces the app's file quota and its limit of 1,000 pending consumer jobs.

## Receive email over SMTP

To set up one address and save incoming messages, follow [Recibir correo en Konae](./guides/receive-email-smtp.md).

The installation can receive email directly. The Kernel listens for SMTP, routes each envelope recipient to a published app and accepts a durable email event before replying `250`. SMTP and [authenticated webhooks](#receive-email-through-a-webhook) use the same event contract. Each declared recipient gets one Function job per message, including messages without attachments.

### Declare the email trigger in the app

Turn on File Intake and Functions. Add an email alias to a source in `app/file-intake.json` and give that source one Function consumer.

```json
{
  "version": 1,
  "sources": [{"id": "mailbox", "version": 1, "email": "invoices"}],
  "consumers": [{"id": "parse-invoices", "source": "mailbox", "function": "parseInvoices"}]
}
```

With a published app ID of `finance`, the declared address is `invoices.finance@inbox.example.net` on an installation that serves `inbox.example.net`. Konae uses the published app ID so apps can reuse aliases. An alias uses up to 24 lowercase letters, digits or hyphens. The alias, dot and app ID together must fit in the 64-byte local part. The operator can bind a shorter address explicitly.

Declare the Function with scheduled access in `app/functions.json`. To read attachments, turn on Files and its dependencies and grant `files.open`. The Kernel passes the same typed metadata for SMTP and HTTP delivery. `from` and `to` describe the envelope. The MIME headers and text remain untrusted. SMTP delivery does not verify SPF, DKIM or DMARC and the event reports these fields as `unverified`.

```ts
import type { EmailEvent, FunctionContext } from "konae:functions";

export async function handle(request: Request, ctx: FunctionContext<"parseInvoices">) {
  const event: EmailEvent = await request.json();
  for (const attachment of event.email.attachments) {
    if (attachment.contentType !== "application/pdf") continue;
    const file = await ctx.files.open(attachment.id);
    if (!file) continue;
    await consumePdf(file.body);
  }
  return new Response(null, { status: 204 });
}
```

Implement `consumePdf` in the app to consume the stream. The Kernel checks the digest of the stored event before running the Function. The Function can open its attachments in any order and receives `null` for IDs outside its event. It can also grant `ocr.scan` and pass an attachment ID to it. Finish reading streams or scanning before calling the first Server Action. The email Function has scheduled authority. Use a scheduled Action to commit app rows.

### Configure the installation

Add `smtp` to the private `$KONAE_DATA_DIR/email-intake.json`. Set mode `0600` and restart the Kernel.

```json
{
  "version": 1,
  "smtp": {
    "bind": "0.0.0.0:2525",
    "hostname": "mx.inbox.example.net",
    "domains": ["inbox.example.net"],
    "maxMessageBytes": 8388608,
    "certificate": "certs/smtp-cert.pem",
    "privateKey": "certs/smtp-key.pem"
  }
}
```

Point the domain's MX record at the SMTP hostname and point that hostname at the installation. Expose TCP port 25 on that machine. In Docker, publish port 25 to the configured container port 2525. Choose a certificate valid for the SMTP hostname to offer STARTTLS. Use paths relative to `KONAE_DATA_DIR` and set the private key to mode `0600`. You can omit both TLS paths for a loopback test.

To add a custom address, add an `addresses` entry to `smtp` with `address`, `appId` and `sourceId`. For example, bind `facturas@inbox.example.net` to app `finance` and source `mailbox`. The installation administrator controls these aliases and the MX records for any additional domains. Apps declare their sources and keep those declarations across export and import. The destination installation chooses which email domains it serves.

### Admission and retries

SMTP rejects unknown recipients before reading the message and accepts mail only for the published sources it serves. The listener limits connections to 32 at a time, with an IP rate limit. At most two SMTP messages are processed concurrently. It can receive four message bodies at once. The installation can admit a burst of 100 recipient deliveries and refills its budget at 30 deliveries per minute. Each recipient binding defaults to six deliveries per minute. A message defaults to 8 MiB and may be configured up to 16 MiB. SMTP discards up to 64 KiB after a message exceeds the configured size so it can return a size refusal and resume the session. A sender that exceeds the discard budget loses the connection. File Intake accepts up to eight attachments. The stored event, including its metadata and attachments, must fit the installation file-size limit and app quota. The app also has a pending-job limit. Public addresses can still receive unwanted mail. The receiver applies these limits and does not classify spam.

Konae returns temporary SMTP failures when it cannot durably accept an event. The sending server can retry. Repeating the exact message bytes with the same envelope for the same source recovers the original event, even if the first delivery arrived by the other transport. The receipt covers the accepted message and enqueued job. The job uses the existing Intake Function policy, with one automatic attempt and a recorded outcome. An interruption after the start leaves an uncertain outcome to inspect before reprocessing.

## Read next

- [Receive files over FTPS](./ftps.md)
- [Upload files](./guides/upload-files.md)
- [Server Actions](./server-actions.md)
- [What Konae offers](./what-konae-offers.md#get-files-into-the-app)

# Upload files

Use `miniapp.files` for the bytes and a mutation for the row that remembers the file's ID.

Files fit a person who uploads from the app's page. A device or a tool that only speaks FTP uses FTPS, and a source whose every new version must become a row uses File intake. [Get files into the app](../what-konae-offers.md#get-files-into-the-app) compares the three.

## In the editor

- To start from an app that already uploads images, choose **New project** and the **File gallery** template.
- To choose who can open a new upload, open **Settings > Features > File storage** on the published app.
- To see what people uploaded, open **Uploads > Live app**. The list is read only.

To add uploads to an app you already have, ask for them in **Describe** or write the code below.

## Before you start

- **The `files` module on.** It needs `auth` on, and the row needs `actions`. **Settings > Features** in the editor lists `files` and `actions`, **Settings > Access > Users** has the `auth` switch, and `module_set` turns each on. Both the Gate and the Kernel refuse a Capsule that uses `miniapp.files` while `files` is off.
- **A signed-in app user to try it.** An upload needs an app session.

## Steps

1. **Add a table that holds the file's ID.** This is from the starter app.

    ```sql
    CREATE TABLE IF NOT EXISTS attachments (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      user_id TEXT NOT NULL,
      file_id TEXT NOT NULL,
      name TEXT NOT NULL,
      size INTEGER NOT NULL CHECK (size >= 0),
      public INTEGER NOT NULL DEFAULT 0 CHECK (public IN (0, 1)),
      created_at INTEGER NOT NULL
    );
    ```

2. **Add a mutation that stores the ID next to the actor.**

    ```json
    "attachments.add": {
      "kind": "mutation",
      "access": "authenticated",
      "statement": "INSERT INTO attachments (user_id, file_id, name, size, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
      "bindings": [
        { "source": "actor", "field": "id" },
        { "source": "input", "key": "fileId", "type": "string", "maxLength": 64 },
        { "source": "input", "key": "name", "type": "string", "maxLength": 180 },
        { "source": "input", "key": "size", "type": "number" },
        { "source": "kernel", "field": "now" }
      ]
    }
    ```

3. **Upload from the page, then record the file.** Attach the listener in JavaScript, because a published app refuses inline handler attributes.

    ```js
    const stored = await miniapp.files.upload(file);   // private to the signed-in user
    await miniapp.actions.call("attachments.add", { fileId: stored.id, name: stored.name, size: stored.size });
    ```

    Pass `{ visibility: "public" }` only when every visitor of a public app may read the bytes.
4. **Show a file with `files.url`.** It returns the path `/_konae/files/<id>` on the app's own origin, which `img`, `fetch` and a link all reach. `files.upload` returns the same path as `url`. `files.list` returns the same path as `url` for each file, without reading the bytes.

    ```js
    image.src = await miniapp.files.url(photo.file_id);
    ```

5. **Publish or remove a file later.** Use the uploader's session. The ID and the `files.url` path stay the same.

    ```js
    await miniapp.files.update(draft.id, { visibility: "public" });
    await miniapp.files.delete(note.file_id);   // { id, deleted: true }
    ```

6. **Clean up when the row fails.** If the row's mutation fails after the upload, delete the file so it does not keep counting against the quota.

    ```js
    try {
      await miniapp.actions.call("attachments.add", { fileId: stored.id, name: stored.name, size: stored.size });
    } catch (error) {
      await miniapp.files.delete(stored.id).catch(() => {});
      throw error;
    }
    ```

## Use an authorized destination

Turn on Files, Actions, and Auth. In `app/files.json`, name the queries that authorize uploads and reads for the destination.

```json
{
  "version": 1,
  "destinations": {
    "attachments": { "upload": "attachments.destination", "read": "attachments.read" }
  }
}
```

In `app/actions.json`, declare both as authenticated queries with a `patientId` string input and an actor ID binding. For an app with a `patient_access` table, the upload query can return the folder as follows.

```sql
SELECT 'patients/' || patient_id AS folder
FROM patient_access
WHERE patient_id = ?1 AND member_id = ?2 AND may_upload = 1
LIMIT 1
```

The read query can return a single row when the same patient and actor have `may_read = 1`. The Kernel treats zero rows as a refusal. Both queries use the app user's ID for `?2`.

Grant `files.save` to an authenticated POST Function. Pass the destination and the parameters when you save the file.

```ts
const stored = await ctx.files.save(name, bytes, {
  to: "attachments",
  input: { patientId },
  idempotencyKey: intentId,
})
```

The destination supplies the folder and read policy. The Kernel checks upload access again before publishing the file. The published read query controls listings, direct file URLs, and Functions, including when `fileAccess` is `app-users`. An export carries the declaration, folder, and file binding.

Set `"retain": true` alongside `upload` and `read` to prevent app users, including the uploader, from deleting a destination file or changing its visibility. The Kernel marks each new file as retained. A package import preserves that mark. Removing the option later leaves marked files protected. The option also protects older files while the destination declares it. An app that omits the option keeps its previous behavior.

Retention applies to Files operations. An operator who replaces a whole deployment or its storage can still lose the data. Keep verified copies. There is no expiry or purge operation for retained files.

A Files folder organizes the catalog on either storage backend. Listing a folder reads the catalog without moving bytes. With [one folder per app](../adr/0027-each-app-has-one-folder-in-the-bucket.md), S3 uses the file ID as the key under `files/`. Older installations can have [named keys](../operate.md#put-existing-files-under-named-s3-keys).

## Check it worked

- After `files_upload`, `files_update` or `files_delete`, read the files back with `files_list`. In the page, that is `miniapp.files.list()`.
- To see every upload in a published app, open **Uploads** in the editor and choose **Live app**. Each row names the person who uploaded the file, who can open it, its size and its date. An agent reads the same list with `project_files_list`, a page at a time. The list never includes file contents, and `uploadedByEmail` is null unless the credential holds `manage_users`.
- Open the `files.url` path in the app and check the file loads. A visitor without a session on a private Deployment gets 401 `authentication-required`. Anyone else who may not read the file gets 404 `File not found.`
- Query the row from step 2 to confirm the ID was stored.

The editor preview keeps files in browser storage, refuses a file over 2 MiB and never reaches the 20 MiB quota. Try a real upload on `konae dev` or a Deployment to exercise the upload URL, checksum, and file store. `konae dev` refuses a file over 2 MiB, as a Deployment does, unless `KONAE_FILE_MAX_BYTES` raises it. Its quota for all files is 1 TiB unless `KONAE_FILES_QUOTA_BYTES` names a lower one, so try the quota refusal on a Deployment. An export carries the files when the app moves.

## How it works

The Kernel stores small files for one Deployment, in its file store. A file is private to the person who uploaded it unless the upload asks for `"public"`. The `files` module option `fileAccess` can let every signed-in app user read ordinary uploads. Member FTPS uploads remain private to the uploader and a destination can define its own read query. Large bytes do not belong in a SQLite column. Keep the file's ID in a row and let the Kernel keep the bytes.

```mermaid
sequenceDiagram
  participant P as Page
  participant K as Kernel
  participant S as File store
  P->>K: transfer_begin
  K-->>P: Upload URL
  P->>K: PUT file
  K->>S: Save bytes
  K-->>P: File ID and URL
  P->>K: GET file
  K->>S: Read if allowed
  S-->>K: File bytes
  K-->>P: File and ETag
```

The SDK requests a temporary URL on the app's origin and uploads the file in a second request. The Kernel checks the session, size, SHA-256 and quota. It stores the bytes on disk or in a bucket and records access in `data/files/index.json`. With [S3 app recovery](../app-recovery.md), S3 must confirm the new recovery point before the Kernel returns the file ID.

Save the ID in a row with `attachments.add`. When the page requests the file URL, the Kernel checks access again. If the browser already has the current version, the Kernel can return HTTP 304 without sending the bytes.

- 1 byte to 2 MiB per file, and 20 MiB of files per Deployment. An operator can change both with `KONAE_FILE_MAX_BYTES` and `KONAE_FILES_QUOTA_BYTES`, and each refusal names the number in force.
- An upload needs an app session. A signed-out visitor on a public Deployment can list and read public files only.
- Only the uploader changes an unretained file's visibility or deletes it. A deleted file stops counting against the quota.

## Share every file with the app's users

The `files` module option `fileAccess` shares ordinary uploads with signed-in users. The destination read query and uploader-only FTPS rule take precedence for those files. Set it to `"app-users"` with `module_set`. The option applies at once, including to existing files. Leave it unset to keep each file's own visibility.

```json
{ "module": "files", "options": { "fileAccess": "app-users" } }
```

In the editor, open **Settings > Features** on a published app, find **File storage** and set **Who can open uploaded files** to **All signed-in users**. That saves through `module_set` too. You can also put the option in `konae.json`, where it takes effect at the next publish.

- Every person signed in to this app lists and reads ordinary uploads, including files uploaded before the policy. Member FTPS files and files with a destination keep their own rules. A signed-out visitor reads none, even on a public app.
- An API key reads no file of the app.
- A page that uploads files as `"public"` or `"private"` stops working until you change it.
- An upload may omit `visibility` or pass `"app-users"`. `"private"` or `"public"` is refused with `File visibility is fixed to app-users by this app.`
- Only the uploader still deletes a file. It stops opening at once. On an installation that keeps [restore points](../operate.md#restore-points-in-the-bucket), its bytes stay in the bucket until the last point that has them expires, up to six weeks later.
- Files list with `visibility: "app-users"`. Each file keeps the visibility it was stored with, and a file uploaded under the policy is stored as private. Removing the policy and publishing again gives every file that stored visibility back, so files uploaded under the policy become private to their uploader.
- An app with this policy has accounts, so its path address needs `acceptSharedOrigin`.

## Refusals you may meet

- `authentication-required` when nobody is signed in.
- `Files must be between 1 byte and 2 MiB.` when the file is empty or too large.
- `This deployment has reached its 20 MiB file quota.`
- `Only the person who uploaded this file may change or delete it.`
- `File visibility is fixed to app-users by this app.` when the app sets `fileAccess` and the upload or change asks for `"private"` or `"public"`.
- `File visibility must be private or public.` when the visibility is unknown, or asks for `"app-users"` in an app without the policy.

## Read next

- [Extract text from files](./extract-text-from-files.md)
- [Add a Server Action](./add-a-server-action.md)
- [Take the app elsewhere](./take-the-app-elsewhere.md)
- [Limits](../limits.md)
- [Examples](../examples.md)

# File intake

File intake stores each new version of a file that a declared source sends. A mutation you name can then record each version in a row, once.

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

3. **Point the consumer at a mutation.** Each consumer names an existing Actions mutation in `actions.json` that runs only SQL, here `photos.accept`. At run time, the Kernel adds `versionId`, `sourceId`, `path`, `sha256` and `size` to its inputs.

### Declaration rules

- The Gate and the Kernel refuse a consumer action with `guard`, `issue`, `notify` or `signal`.
- A consumer's fixed `input` object may set only fields that the action declares.
- The action cannot read the blob or the host filesystem. It can update app rows through its declared SQL statement.
- Source and consumer IDs use ASCII letters, digits, `_` and `-`.
- Source version 1 is the only supported declaration version. Each source supports the `delivery-key-or-current-path-sha256` replay rule.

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

The local command uses the same `accept_staged` operation that a trusted FTPS adapter calls. It runs under the local operator's OS account against the test data that `konae dev` prepares. The adapter resolves the current Deployment, authenticates its credential, binds that credential to one app and declared source, and then passes the completed staged file, normalized relative path and optional delivery key. The operation rechecks the current Deployment and pinned source declaration after it acquires the app write lock.

With a delivery key, retries return the original version ID when source, key, path and SHA-256 match. Reusing a source key with another path or digest fails. Without a key, the Kernel compares the content hash with the current version at that source path.

- The same current bytes return the same version.
- Changed bytes create a new version.
- If an old payload arrives after a replacement, it becomes a new replacement version, because the old hash is no longer current.

The Kernel stages each blob under the shared app quota. Under the app write lock it checks replay and quota, then commits the immutable version, source-scoped delivery identity, current path and pending consumer rows together. The command reports success only after that commit. A crash before the commit can leave an unreferenced staged blob, which package export and quota ignore.

Each version is a durable intake event. Consumer jobs store the version metadata, input and exact declared Actions mutation accepted with the event. The dispatcher runs one job per app turn. It commits the action, a unique `(version, consumer)` effect record and the completed job in one SQLite transaction. A retry after a crash either sees the complete effect or runs the rolled-back action again.

## Move and recover

The `file-intake` module registers its reserved app tables and its blob inventory. Package export includes the database records and private blob bytes through the existing database and files components. The inventory counts those bytes with Files under the same app quota, even when the Files module is off. Import restores the references and wakes pending jobs. Kernel startup also recovers leased jobs and wakes each served app.

## FTPS and File intake

New FTPS destinations use `app/ftp.json` and do not require the `file-intake` module. The legacy FTPS adapter can bind installation credentials to a published File intake source, and the operator binds it to the [listener](./ftps.md) only after the source is published. [Receive files over FTPS](./ftps.md) covers both paths.

## Read next

- [Receive files over FTPS](./ftps.md)
- [Upload files](./guides/upload-files.md)
- [Server Actions](./server-actions.md)
- [What Konae offers](./what-konae-offers.md#get-files-into-the-app)

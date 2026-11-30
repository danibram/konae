# Receive files over FTPS

An app can take uploads over FTPS from an app user or from a device. The app declares where uploads go, and the operator runs one listener.

Pick FTPS when the sender has no browser and speaks only FTP, such as a meter or a scanner. A person on the app's page uses [Files](./guides/upload-files.md). A source whose every new version must become a row uses [File intake](./file-intake.md). [What Konae offers](./what-konae-offers.md#get-files-into-the-app) compares the three.

FTPS accepts uploads only. It does not list, download, append, rename or delete files. The listener requires TLS on the control connection and on the data connection.

Two people set it up. The app owner declares destinations in `app/ftps.json` and issues device credentials. The operator configures the listener once in `$KONAE_DATA_DIR/ftps.json`.

## Steps

1. **Declare the destinations.** Add `app/ftps.json` to the app folder. Each destination accepts uploads from a signed-in app user (`member`) or from a device credential the owner issues (`device`).

   ```json
   {
     "version": 1,
     "destinations": {
       "photos": { "kind": "member" },
       "meters": { "kind": "device", "folder": "readings" }
     }
   }
   ```

2. **Turn on the modules a member destination needs.** A member destination needs `auth` and `files`. A device destination needs neither `file-intake` nor `actions`.
3. **Publish the app.** Publishing applies the destinations.
4. **Issue a credential.** For a device, open **Access > Integrations > FTPS device credentials** in the editor and create one. Copy the password when Konae shows it, because Konae shows it once. For an app user, the app's page asks the app's runtime MCP for a 10-minute credential. [Credentials](#credentials) has the tools for both.
5. **Configure the listener.** The operator writes `$KONAE_DATA_DIR/ftps.json`, opens the ports and restarts the Kernel. See [Configure the installation](#configure-the-installation).
6. **Upload.** Point an FTPS client at the listener with the credential. See [Connect and upload](#connect-and-upload).

## Check it worked

Read `ftps_credentials_list` after you create, rotate or revoke a device credential. For a member upload, read `ftps_upload_status { uploadId }`. When the receipt names a `fileId`, the app can open that file as the app user who uploaded it.

## Choose who can upload

| Declaration | Who can upload | What happens |
| --- | --- | --- |
| `{"kind":"member"}` | A signed-in app user with an active session | The app's session issues a credential that expires after 10 minutes. It accepts one confirmed upload. The upload goes into Files and stays private to the app user who uploaded it, even when `files.fileAccess` is `app-users`. |
| `{"kind":"device"}` | A device or team that holds the owner's credential | The owner issues a permanent credential for this one destination. It accepts many uploads and has no human actor. Konae records each upload internally as durable Intake data. The app does not need the `file-intake` or `actions` module for this destination. |

## Declare destinations

- `app/ftps.json` has `version` 1 and declares between 1 and 32 destinations. The file holds at most 65536 bytes.
- A destination ID uses 1 to 64 ASCII letters, digits, `_` or `-`.
- `kind` is `member` or `device`.
- A device `folder` is optional. It is a normalized relative path of at most 1024 bytes. It cannot start with `/`, contain `\\`, contain an empty, `.` or `..` path component, or contain control characters. The server puts the uploaded relative path beneath that folder.

A file that breaks a rule is refused with code `ftps.invalid`.

## Credentials

A member credential is temporary and belongs to one upload. The app's runtime MCP provides `ftps_upload_create { destination }` and `ftps_upload_status { uploadId }`.

- The create response contains `credentialId`, `host`, `port`, `username`, `password`, optional `expiresAt` and optional `uploadId`.
- The status response never contains the password.
- Call both tools from the app's own origin with its current app session. Send a `tools/call` request to `/_konae/mcp`, under the app's base path when it has a path address.
- Keep the returned `uploadId` to check the result after the client uploads.

An owner with `manage_users` manages device credentials through the owner's MCP, as well as in the editor:

- `ftps_credentials_list { projectId }`
- `ftps_device_create { projectId, destination, label }`
- `ftps_device_rotate { projectId, credentialId }`
- `ftps_credential_revoke { projectId, credentialId }`

Create and rotate return a password once. List and revoke return credential metadata. Read `ftps_credentials_list` after a change to confirm it.

Konae stores salted password hashes in the private `data/secrets.sqlite` database, outside the app package.

## Configure the installation

The operator owns TLS certificates, port exposure, listener limits and any advertised address. App owners manage destinations and device credentials through the app tools.

1. **Write the installation file.** Create `$KONAE_DATA_DIR/ftps.json` with mode `0600`.

   ```json
   {
     "bind": "0.0.0.0:2121",
     "passivePorts": [31000, 31010],
     "certificate": "certs/ftps.pem",
     "privateKey": "certs/ftps-key.pem",
     "maxUploadBytes": 16777216,
     "advertisedHost": "ftps.example.com",
     "advertisedPort": 2121
   }
   ```

2. **Store the certificate and key.** Put them under the installation data directory, outside app folders. Only the installation owner may read the private key.
3. **Open the ports.** Open the control port and the full passive port range in the host firewall and in any router. In a container, publish those ports to the Kernel container.
4. **Restart the Kernel.** The Kernel reads the installation file when it starts.

The file sets the bind address, the passive port range, the certificate, the private key and the upload limits.

- `advertisedHost` and `advertisedPort` set the control address Konae returns with a credential.
- Set `passiveHost` when a NAT or proxy needs the listener to announce a different passive data address.
- Clients use explicit TLS, with `AUTH TLS` for control and `PROT P` for file data.

Each kind of change applies at its own time:

- A change to `$KONAE_DATA_DIR/ftps.json` applies when the Kernel restarts.
- A change to `app/ftps.json` applies when the app is published.
- Creating, rotating or revoking a credential applies on the running listener. Rotation invalidates the previous password.

## Connect and upload

Use an FTPS client that trusts the configured certificate. The username is `k1.<appKey>.<credentialId>`. Never put the password in a shell command or an agent prompt. Let the client prompt for it.

```sh
curl --fail --ssl-reqd --user 'k1.<appKey>.<credentialId>' \
  --upload-file sample.txt ftp://ftps.example.com:2121/sample.txt
```

A member credential covers one confirmed upload. If the client loses the final `226` response, read `ftps_upload_status` before you retry.

The listener stages bytes in a private installation directory. It confirms only complete uploads that the destination accepts. A device credential can send many files to its destination, including separate deliveries with identical bytes.

## Move an app

The destination declaration travels with the app folder. Use `konae pull` to bring the published declaration into a local folder. Then use `konae export` or the app-folder export to carry it to another installation.

- The receiving operator configures that installation's listener and TLS settings.
- A normal app export leaves device credentials in the source installation. Issue new credentials on the destination.
- Move an app with member uploads to a Kernel that supports member FTPS uploads. That Kernel restores their bytes and keeps each file private to the app user who uploaded it.

[S3 app recovery](./app-recovery.md) works differently. The encrypted recovery point restores confirmed device credentials. The operator still sets up the listener and TLS files again. Member credentials expire, and the app user can look up confirmed receipts after signing in again.

## Legacy intake credentials

Installations that already use the legacy `credentials` entries in `$KONAE_DATA_DIR/ftps.json` keep working. Those entries bind a username and password to a published `file-intake` source.

Keep them only as a migration path. Replace each binding with a destination declaration and an owner-issued device credential. The legacy format has no app-scoped lifecycle and no one-time password handling.

## Read next

- [What Konae offers](./what-konae-offers.md#get-files-into-the-app)
- [Upload files](./guides/upload-files.md)
- [File intake](./file-intake.md)
- [Operate an installation](./operate.md)

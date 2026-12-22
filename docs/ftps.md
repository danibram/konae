# Receive files over FTP or FTPS

An app can take uploads over FTP or FTPS from an app user or from a device. The app declares where uploads go, and the operator runs one listener.

Use FTPS for senders that support TLS. For an older meter or scanner that speaks only unencrypted FTP, explicitly allow FTP on its destination and on the installation. A person on the app's page uses [Files](./guides/upload-files.md). A source whose every new version must become a row uses [File intake](./file-intake.md). [What Konae offers](./what-konae-offers.md#get-files-into-the-app) compares the three.

The listener accepts uploads only. It does not list, download, append, rename or delete files. Destinations require TLS on the control and data connections by default. A destination with `transport: "plain-allowed"` also accepts unencrypted FTP when the operator enables it. Apps with different policies can share one listener and port.

Two people set it up. The app owner declares destinations in `app/ftp.json` and issues device credentials. The operator configures the listener once in `$KONAE_DATA_DIR/ftp.json`.

When upgrading from 0.13.0, rename the existing settings files to `ftp.json` before publishing the app or restarting the listener.

## Steps

1. **Declare the destinations.** Add `app/ftp.json` to the app folder. Each destination accepts uploads from a signed-in app user (`member`) or from a device credential the owner issues (`device`).

   ```json
   {
     "version": 1,
     "destinations": {
       "photos": { "kind": "member" },
       "meters": { "kind": "device", "folder": "readings", "transport": "plain-allowed" }
     }
   }
   ```

2. **Turn on the modules a member destination needs.** A member destination needs `auth` and `files`. A device destination needs neither `file-intake` nor `actions`.
3. **Publish the app.** Publishing applies the destinations.
4. **Issue a credential.** For a device, open **Settings > Connections > FTP / FTPS device credentials** in the editor and create one. Copy the password when Konae shows it, because Konae shows it once. For an app user, the app's page asks the app's runtime MCP for a 10-minute credential. [Credentials](#credentials) has the tools for both.
5. **Configure the listener.** The operator writes `$KONAE_DATA_DIR/ftp.json`, opens the ports and restarts the Kernel. See [Configure the installation](#configure-the-installation).
6. **Upload.** Point an FTP or FTPS client at the listener with the credential, using the transport its connection response permits. See [Connect and upload](#connect-and-upload).

## Check it worked

Read `ftps_credentials_list` after you create, rotate or revoke a device credential. For a member upload, read `ftps_upload_status { uploadId }`. When the receipt names a `fileId`, the app can open that file as the app user who uploaded it.

## Choose who can upload

| Declaration | Who can upload | What happens |
| --- | --- | --- |
| `{"kind":"member"}` | A signed-in app user with an active session | The app's session issues a credential that expires after 10 minutes. It accepts one confirmed upload. The upload goes into Files and stays private to the app user who uploaded it, even when `files.fileAccess` is `app-users`. |
| `{"kind":"device"}` | A device or team that holds the owner's credential | The owner issues a permanent credential for this one destination. It accepts many uploads and has no human actor. Konae records each upload internally as durable Intake data. The app does not need the `file-intake` or `actions` module for this destination. |

To process each new device version, turn on Actions, File intake and Functions. Declare a consumer whose source is `ftps:<destination>` and whose Function has scheduled access. Receipt of the upload and completion of the Function are separate. The [byte counter](../examples/byte-counter/README.md) records the number of bytes accepted for each version.

## Declare destinations

- `app/ftp.json` has `version` 1 and declares between 1 and 32 destinations. The file holds at most 65536 bytes.
- A destination ID uses 1 to 64 ASCII letters, digits, `_` or `-`.
- `kind` is `member` or `device`.
- `transport` is `tls-required` or `plain-allowed`. Omission means `tls-required`, including existing declarations. `plain-allowed` permits both FTP and FTPS. Enabling FTP on the installation never relaxes a destination that requires TLS.
- A device `folder` is optional. It is a normalized relative path of at most 1024 bytes. It cannot start with `/`, contain `\\`, contain an empty, `.` or `..` path component, or contain control characters. The server puts the uploaded relative path beneath that folder.

A file that breaks a rule is refused with code `ftps.invalid`.

## Credentials

A member credential is temporary and belongs to one upload. The app's runtime MCP provides `ftps_upload_create { destination }` and `ftps_upload_status { uploadId }`.

- The create response contains `credentialId`, `host`, `port`, `username`, `password`, optional `expiresAt` and optional `uploadId`. It also names `destination`, `transport`, `tlsAvailable`, `plainFtpAvailable` and `available`.
- `transport` is the app policy. `tlsAvailable` reports whether the installation has configured TLS. `plainFtpAvailable` is true only when both the destination and installation permit FTP. `available` is false when the operator must configure TLS before this destination can receive files.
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

1. **Write the installation file.** Create `$KONAE_DATA_DIR/ftp.json` with mode `0600`.

   ```json
   {
     "bind": "0.0.0.0:2121",
     "allowPlainFtp": true,
     "passivePorts": [31000, 31010],
     "certificate": "certs/ftps.pem",
     "privateKey": "certs/ftps-key.pem",
     "maxUploadBytes": 16777216,
     "advertisedHost": "ftps.example.com",
     "advertisedPort": 2121
   }
   ```

2. **Store the certificate and key for FTPS.** Put them under the installation data directory, outside app folders. Only the installation owner may read the private key.
3. **Open the ports.** Open the control port and the full passive port range in the host firewall and in any router. In a container, publish those ports to the Kernel container.
4. **Apply the listener settings.** If the installation uses `KONAE_STORAGE_*`, confirm the settings with `storage-config-save` while the server is stopped. Start the server to load the listener. [Save installation configuration in S3](./operate.md#configuration-and-historical-copies)

The file sets the bind address, the passive port range, the certificate, the private key and the upload limits.

- `advertisedHost` and `advertisedPort` set the control address Konae returns with a credential.
- Set `passiveHost` when a NAT or proxy needs the listener to announce a different passive data address.
- `allowPlainFtp` defaults to `false`. With certificates and `allowPlainFtp: true`, one listener accepts FTP for destinations that allow it and FTPS for every destination.
- To run FTP without certificates, set `allowPlainFtp: true` and omit both `certificate` and `privateKey`. Destinations that require TLS and legacy credentials cannot log in there. The listener does not advertise FTPS.
- Set both certificate and key, or neither. An installation that disables plain FTP requires both.
- FTPS uses explicit TLS, with `AUTH TLS` for control and `PROT P` for file data. For a required destination, Konae refuses USER before requesting a password on an unencrypted connection. After login it refuses unprotected data connections and `PROT C`, including after PASV or EPSV.

Each kind of change applies at its own time:

- A change to `$KONAE_DATA_DIR/ftp.json` applies when the Kernel restarts. On an installation backed by S3, confirm the change before restarting.
- A change to `app/ftp.json` applies when the app is published.
- Creating, rotating or revoking a credential applies on the running listener. Rotation invalidates the previous password.

## Connect and upload

Use an FTPS client that trusts the configured certificate. The username is `k1.<appKey>.<credentialId>`. Never put the password in a shell command or an agent prompt. Let the client prompt for it.

```sh
curl --fail --ssl-reqd --user 'k1.<appKey>.<credentialId>' \
  --upload-file sample.txt ftp://ftps.example.com:2121/sample.txt
```

For a destination whose connection response permits plain FTP, omit `--ssl-reqd`. FTP sends the password and file contents without encryption. Use this only for a sender and network where you accept that exposure.

A member credential covers one confirmed upload. If the client loses the final `226` response, read `ftps_upload_status` before you retry.

The listener stages bytes in a private installation directory. It confirms only complete uploads that the destination accepts. A device credential can send many files to its destination, including separate deliveries with identical bytes.

## Move an app

The destination declaration, including each transport policy, travels with the app folder. Use `konae pull` to bring the published declaration into a local folder. Then use `konae export` or the app-folder export to carry it to another installation.

- The receiving operator configures that installation's listener and TLS settings.
- A normal app export leaves device credentials in the source installation. Issue new credentials on the destination.
- Move an app with member uploads to a Kernel that supports member FTPS uploads. That Kernel restores their bytes and keeps each file private to the app user who uploaded it.

[Installation storage in S3](./operate.md#installation-storage-in-s3) restores the confirmed listener settings and device credentials. Provide the TLS files on the replacement server. Member credentials expire, and the app user can look up confirmed receipts after signing in again. With [legacy single-app recovery](./app-recovery.md), the operator also supplies the listener settings.

## Legacy intake credentials

Installations that already use the legacy `credentials` entries in `$KONAE_DATA_DIR/ftp.json` keep working. Those entries bind a username and password to a published `file-intake` source. They always require TLS on control and data connections, even when `allowPlainFtp` is true.

Keep them only as a migration path. Replace each binding with a destination declaration and an owner-issued device credential. The legacy format has no app-scoped lifecycle and no one-time password handling.

## Read next

- [What Konae offers](./what-konae-offers.md#get-files-into-the-app)
- [Upload files](./guides/upload-files.md)
- [File intake](./file-intake.md)
- [Operate an installation](./operate.md)

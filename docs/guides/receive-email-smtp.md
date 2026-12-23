# Receive email in an app

This example creates `orders.finance@inbox.konae.es` and saves the sender, subject and text of each message in the app `finance`. Replace `finance` with your app's ID and the DNS names with those of your installation.

## Before you start

- **A Kernel that receives mail.** Use a Konae build that includes the incoming SMTP receiver and can run Functions. [Run an installation](../operate.md) covers the settings.
- **Access to the installation.** You need the `KONAE_DATA_DIR` directory and the DNS records of your domain.
- **An open port 25.** The server needs a public IP address and must accept **incoming** connections on TCP port 25. If a router or firewall is in front, open that port to the machine that runs Konae.
- **A certificate.** Prepare a PEM certificate and its key for the SMTP server name. They let the server offer STARTTLS. You can skip both files for the first loopback test.

## 1. Publish the receiver in the app

Turn on **Data and actions**, **Server functions** and **File intake** for the app. In an existing app, add these declarations to its files. Keep its current Functions, Actions and sources.

In `app/file-intake.json`, link the address to the Function.

```json
{
	"version": 1,
	"sources": [{"id": "mail", "version": 1, "email": "orders"}],
	"consumers": [{"id": "receive", "source": "mail", "function": "receiveMail"}]
}
```

In `app/functions.json`, declare the handler with scheduled access and grant it the Action that writes the message.

```json
{
	"version": 1,
	"functions": {
		"receiveMail": {
			"entry": "functions/receive-mail.ts",
			"access": "scheduled",
			"actions": ["inbox.record"]
		}
	}
}
```

Add the table to `app/schema.sql`.

```sql
CREATE TABLE IF NOT EXISTS inbox_messages (
	id TEXT PRIMARY KEY NOT NULL,
	sender TEXT,
	subject TEXT,
	body TEXT
);
```

Add the Action to `app/actions.json`.

```json
{
	"version": 1,
	"actions": {
		"inbox.record": {
			"kind": "mutation",
			"access": "scheduled",
			"statement": "INSERT INTO inbox_messages (id, sender, subject, body) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(id) DO NOTHING",
			"bindings": [
				{"source": "input", "key": "id", "type": "string"},
				{"source": "input", "key": "sender", "type": "string", "nullable": true},
				{"source": "input", "key": "subject", "type": "string", "nullable": true},
				{"source": "input", "key": "body", "type": "string", "maxLength": 10000, "nullable": true}
			]
		}
	}
}
```

Create `app/functions/receive-mail.ts`.

```ts
import type { EmailEvent, FunctionContext } from "konae:functions";

function excerpt(value: string | null | undefined) {
	return value?.slice(0, 10000).replace(/[\uD800-\uDBFF]$/, "").trim() || null;
}

export async function handle(request: Request, ctx: FunctionContext<"receiveMail">) {
	const { email }: EmailEvent = await request.json();
	await ctx.actions.call("inbox.record", {
		id: email.id,
		sender: email.from || null,
		subject: excerpt(email.subject),
		body: excerpt(email.text),
	});
	return new Response(null, { status: 204 });
}
```

Publish the app. Use its **published ID** to form the address `orders.<appId>@inbox.konae.es`. The table keeps up to 10,000 UTF-16 units each for the subject and the plain text. A message without that part, or with an empty envelope sender, saves NULL in that column. Konae keeps the event and its attachments in the app's private storage.

## 2. Test SMTP on the server itself

Save this configuration in `$KONAE_DATA_DIR/email-intake.json`. If the file already exists, add the `smtp` key to its JSON. The Kernel's user must be able to read the file. Set its permissions to `0600`.

```json
{
	"version": 1,
	"smtp": {
		"bind": "0.0.0.0:2525",
		"hostname": "mx.inbox.konae.es",
		"domains": ["inbox.konae.es"],
		"maxMessageBytes": 8388608
	}
}
```

The repository's Compose file uses `/data`. An exported app's Compose file uses `/kernel`. With the service running, read the owner of its data directory and install the whole JSON file with that UID and GID.

```sh
kernel_owner=$(docker compose exec -T kernel sh -ec 'stat -c %u:%g "$KONAE_DATA_DIR"')
docker compose exec -T --user "$kernel_owner" kernel sh -ec '
	umask 077
	temp=$(mktemp "$KONAE_DATA_DIR/.email-intake.XXXXXX")
	cat > "$temp"
	mv "$temp" "$KONAE_DATA_DIR/email-intake.json"
' < email-intake.json
```

Add this port to the service and recreate it with your usual Compose command. The test mapping listens only on the server itself.

```yaml
services:
  kernel:
    ports:
      - "127.0.0.1:2525:2525/tcp"
```

On a native installation, use `127.0.0.1:2525` as `smtp.bind` for the test and restart the Kernel.

On the server, send a test message with Python. Change the recipient to the address from the previous step.

```python
import email.policy
import smtplib
from email.message import EmailMessage
from email.utils import formatdate, make_msgid

message = EmailMessage()
message["From"] = "test@example.invalid"
message["To"] = "orders.finance@inbox.konae.es"
message["Subject"] = "Konae receive test"
message["Date"] = formatdate(localtime=True)
message["Message-ID"] = make_msgid(domain="example.invalid")
message.set_content("Konae received this message.")

with smtplib.SMTP("127.0.0.1", 2525, timeout=10) as smtp:
	smtp.send_message(message)

print("Konae confirmed the SMTP delivery.")
```

Check that the app has a row. Query its database with the owner tools, or open a read-only copy of the app's SQLite file and run:

```sql
SELECT sender, subject, body FROM inbox_messages ORDER BY rowid DESC LIMIT 5;
```

To test an HTML-only message, remove the Subject header from the example and use `message.set_content("<p>Test</p>", subtype="html")`. Send the second message and check that its row has NULL in `subject` and `body`.

To test both limits, use `message.set_content("a" * 10001)` and replace `smtp.send_message(message)` with `smtp.sendmail("", [message["To"]], message.as_bytes(policy=email.policy.SMTP))`. Check with SQL that the sender is NULL and that `length(body)` is 10000.

A successful SMTP reply means Konae saved the event and queued the Function. The row means the Function finished too.

## 3. Receive mail from the internet

1. Put the certificate and the key in `certs/` inside `KONAE_DATA_DIR`. Add these fields to the `smtp` object. The Kernel's user must be able to read the key, and the key needs `0600` permissions.

	```json
	{
		"certificate": "certs/smtp-cert.pem",
		"privateKey": "certs/smtp-key.pem"
	}
	```

2. Change the Docker mapping to `"25:2525/tcp"` and recreate the service. On a native installation, forward TCP port 25 to Konae's listener, or set `smtp.bind` to `0.0.0.0:25` if the process may open it. The certificate lets the sending server negotiate STARTTLS. [STARTTLS for SMTP](https://www.rfc-editor.org/rfc/rfc3207.html).
3. Create an **A** record for `mx.inbox.konae.es` with the server's public IPv4 address. Publish **AAAA** only if port 25 is also open over IPv6.
4. Create an **MX** record for `inbox.konae.es` with priority `10` and target `mx.inbox.konae.es`. On Cloudflare, leave the SMTP server's record as **DNS only**. The mail records of `konae.es` stay as they are, and Konae uses the subdomain. [DNS records for email](https://developers.cloudflare.com/dns/manage-dns-records/how-to/email-records/) · [SMTP port](https://www.rfc-editor.org/rfc/rfc5321.html#section-4.5.4.2).
5. Run these checks from another network that allows outgoing connections to port 25.

	```sh
	dig +short MX inbox.konae.es
	dig +short A mx.inbox.konae.es
	openssl s_client -starttls smtp -connect mx.inbox.konae.es:25 \
		-servername mx.inbox.konae.es -verify_hostname mx.inbox.konae.es -verify_return_error
	```

6. Send a message from your usual account to `orders.finance@inbox.konae.es`. Check its subject and text in the app.

If the server answers `550` for the recipient, check the domain, the alias and the ID of the published app. If it answers `451` or `452`, check the app's state, its quota and the queue. The sender may retry those temporary failures. If nothing connects, check the MX record, the firewall and whether your hosting provider allows port 25.

Konae limits connections, size and rate. With the values above, an SMTP message can take up to 8 MiB and hold up to eight attachments. The saved event, with its metadata and attachments, must also fit in `KONAE_FILE_MAX_BYTES`, 2 MiB by default. A public address can receive spam. The sender's details come from the message and do not prove who sent it.

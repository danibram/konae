# Recibir correo en Konae

Este ejemplo crea `entrada.finance@inbox.konae.es` y guarda el remitente, el asunto y el texto de cada mensaje en la app `finance`. Sustituye `finance` por el ID real de tu app y los nombres DNS por los de tu instalación.

## Antes de empezar

- Usa una build de Konae que incluya el receptor SMTP entrante y pueda ejecutar Functions. [Configuración del Kernel](../operate.md).
- Ten acceso al directorio `KONAE_DATA_DIR` y a los registros DNS de tu dominio.
- Comprueba que tu servidor tiene una IP pública y admite conexiones **entrantes** al puerto TCP 25. Si hay un router o un cortafuegos delante, abre ese puerto hasta la máquina que ejecuta Konae.
- Prepara un certificado PEM y su clave para el nombre del servidor SMTP. Los usarás para ofrecer STARTTLS. Para la primera prueba por loopback puedes omitir los dos archivos.

## 1. Publica el receptor de la app

Activa **Actions**, **Functions** y **File Intake** en la app. En una app existente, añade estas declaraciones a sus archivos. Conserva sus Functions, Actions y fuentes actuales.

En `app/file-intake.json`, vincula la dirección a la Function.

```json
{
	"version": 1,
	"sources": [{"id": "correo", "version": 1, "email": "entrada"}],
	"consumers": [{"id": "recibir", "source": "correo", "function": "receiveMail"}]
}
```

En `app/functions.json`, declara el handler con acceso programado y concédele la Action que escribe el correo.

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

Añade la tabla a `app/schema.sql`.

```sql
CREATE TABLE IF NOT EXISTS inbox_messages (
	id TEXT PRIMARY KEY NOT NULL,
	sender TEXT,
	subject TEXT,
	body TEXT
);
```

Añade la Action a `app/actions.json`.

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

Crea `app/functions/receive-mail.ts`.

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

Publica la app. Usa su **ID publicado** para formar la dirección `entrada.<appId>@inbox.konae.es`. Esta tabla guarda hasta 10.000 unidades UTF-16 por campo para el asunto y el texto plano. Un mensaje sin esa parte o con remitente de sobre vacío guarda NULL en el campo correspondiente. Konae conserva el evento y sus adjuntos en el almacenamiento privado de la app.

## 2. Prueba SMTP en el propio servidor

Guarda esta configuración en `$KONAE_DATA_DIR/email-intake.json`. Si el archivo ya existe, incorpora la clave `smtp` al JSON existente. Haz que el usuario del Kernel pueda leer el archivo y ponle permisos `0600`.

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

El Compose del repositorio usa `/data`. El de una app exportada usa `/kernel`. Con el servicio arrancado, lee el propietario de su directorio de datos e instala el JSON completo con ese UID y GID.

```sh
kernel_owner=$(docker compose exec -T kernel sh -ec 'stat -c %u:%g "$KONAE_DATA_DIR"')
docker compose exec -T --user "$kernel_owner" kernel sh -ec '
	umask 077
	temp=$(mktemp "$KONAE_DATA_DIR/.email-intake.XXXXXX")
	cat > "$temp"
	mv "$temp" "$KONAE_DATA_DIR/email-intake.json"
' < email-intake.json
```

Añade este puerto al servicio y vuelve a crearlo con tu comando de Compose habitual. El mapeo de prueba solo escucha en el propio servidor.

```yaml
services:
  kernel:
    ports:
      - "127.0.0.1:2525:2525/tcp"
```

En una instalación nativa, usa `127.0.0.1:2525` como `smtp.bind` para la prueba y reinicia el Kernel.

En el servidor, envía un mensaje de prueba con Python. Cambia el destinatario por la dirección calculada en el paso anterior.

```python
import email.policy
import smtplib
from email.message import EmailMessage
from email.utils import formatdate, make_msgid

message = EmailMessage()
message["From"] = "prueba@example.invalid"
message["To"] = "entrada.finance@inbox.konae.es"
message["Subject"] = "Prueba de recepción en Konae"
message["Date"] = formatdate(localtime=True)
message["Message-ID"] = make_msgid(domain="example.invalid")
message.set_content("Konae ha recibido este mensaje.")

with smtplib.SMTP("127.0.0.1", 2525, timeout=10) as smtp:
	smtp.send_message(message)

print("Konae confirmó la recepción SMTP.")
```

Comprueba que la app tiene una fila. Puedes consultar su base con las herramientas de propietario, o abrir una copia de lectura de la SQLite de la app y ejecutar:

```sql
SELECT sender, subject, body FROM inbox_messages ORDER BY rowid DESC LIMIT 5;
```

Para probar un mensaje solo HTML, quita la cabecera Subject del ejemplo y usa `message.set_content("<p>Prueba</p>", subtype="html")`. Envía el segundo mensaje y comprueba que su fila tiene `subject` y `body` a NULL.

Para probar ambos límites, usa `message.set_content("a" * 10001)` y sustituye `smtp.send_message(message)` por `smtp.sendmail("", [message["To"]], message.as_bytes(policy=email.policy.SMTP))`. Comprueba con SQL que el remitente es NULL y que `length(body)` vale 10000.

El éxito de SMTP confirma que Konae guardó el evento y encoló la Function. La fila confirma que la Function también terminó.

## 3. Abre la recepción desde Internet

1. Coloca el certificado y la clave en `certs/` dentro de `KONAE_DATA_DIR`. Usa estos campos en el objeto `smtp`. La clave debe poder leerla el usuario del Kernel y debe tener permisos `0600`.

	```json
	{
		"certificate": "certs/smtp-cert.pem",
		"privateKey": "certs/smtp-key.pem"
	}
	```

2. Cambia el mapeo Docker a `"25:2525/tcp"` y vuelve a crear el servicio. En una instalación nativa, redirige el TCP 25 al listener de Konae o configura `smtp.bind` en `0.0.0.0:25` si el proceso tiene permiso para abrirlo. El certificado permite que el servidor remitente negocie STARTTLS. [STARTTLS para SMTP](https://www.rfc-editor.org/rfc/rfc3207.html).
3. Crea un registro **A** para `mx.inbox.konae.es` con la IPv4 pública del servidor. Publica **AAAA** solo si el puerto 25 también está disponible por IPv6.
4. Crea un registro **MX** para `inbox.konae.es`, con prioridad `10` y destino `mx.inbox.konae.es`. Si usas Cloudflare para el DNS, deja el registro del servidor SMTP en **Solo DNS**. Así conservas los registros de correo de `konae.es` y usas el subdominio para Konae. [DNS para recibir correo](https://developers.cloudflare.com/dns/manage-dns-records/how-to/email-records/) · [Puerto SMTP](https://www.rfc-editor.org/rfc/rfc5321.html#section-4.5.4.2).
5. Ejecuta las comprobaciones desde otra red con acceso saliente al puerto 25.

	```sh
	dig +short MX inbox.konae.es
	dig +short A mx.inbox.konae.es
	openssl s_client -starttls smtp -connect mx.inbox.konae.es:25 \
		-servername mx.inbox.konae.es -verify_hostname mx.inbox.konae.es -verify_return_error
	```

6. Envía un mensaje desde tu cuenta habitual a `entrada.finance@inbox.konae.es`. Comprueba en la app el asunto y el texto del nuevo mensaje.

Si el servidor contesta `550` al destinatario, comprueba el dominio, el alias y el ID de la app publicada. Si contesta `451` o `452`, revisa el estado de la app, la cuota y la cola. El remitente puede reintentar esos fallos temporales. Si ni siquiera conecta, revisa el MX, el cortafuegos y el puerto 25 de tu proveedor de alojamiento.

Konae limita conexiones, tamaño y ritmo. Con los valores del ejemplo, el mensaje SMTP puede ocupar hasta 8 MiB y contener hasta ocho adjuntos. El evento guardado, con sus metadatos y adjuntos, también debe caber en `KONAE_FILE_MAX_BYTES`. El valor por defecto es 2 MiB. La dirección pública puede recibir spam. Los datos del remitente son información del mensaje y no prueban su identidad.

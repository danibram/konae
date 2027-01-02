# Extract text from files

Use the `ocr` module to read text from a PDF or image, or [extract pages from a document](#read-a-page-range). A Function receives the extracted text. An Intake Function can record the text with a Server Action. An authenticated HTTP POST Function can also save a new file if it declares `files.save`. Cron Functions cannot declare `ocr.scan`.

## Before you start

- Enable `auth`, then `files`, then `ocr`. Enable `functions` for the handler. Files requires Auth even for Intake, whose handler runs without a signed-in user. The owner enables Files in **Settings > Features** or through owner MCP. Changing Auth requires `manage_users`. Changing Files and OCR requires `publish`. In a local app, set each module's `on` field in `konae.json`. For a published app, use [Settings > Features or the owner's MCP](./manage-modules.md#turn-on-an-app-module).
- Run the app on `konae dev` or a Deployment with a configured Functions runner. The installation needs an [OCR adapter and language models](../operate.md#configure-documents-ocr-ftps-and-app-mcp). The default images include English and Spanish.
- Upload a PDF, PNG, JPEG, TIFF, or WebP file through [Files](./upload-files.md). Use a file ID returned by the upload. The whole-file call accepts up to 64 MiB per file and 32 pages per PDF, and returns up to 512 KiB of text. For longer PDFs, request a page range. The installation's upload limit still applies.

## Scan an uploaded file

1. Add this entry to the `functions` object in `app/functions.json`. The `ocr.scan` grant allows this authenticated POST to scan files the signed-in user can read.

	```json
	"scan": {
		"entry": "functions/scan.ts",
		"mount": "/api/scan",
		"methods": ["POST"],
		"access": "authenticated",
		"actions": [],
		"operations": ["ocr.scan"],
		"client": {
			"input": { "id": "string" },
			"responses": { "200": { "text": "string" }, "204": null }
		}
	}
	```

2. Save the handler as `app/functions/scan.ts`.

	```ts
	import type { FunctionContext } from "konae:functions";

	export async function handle(request: Request, ctx: FunctionContext<"scan">) {
		const body: { id?: unknown } | null = await request.json().catch(() => null);
		if (typeof body?.id !== "string") return new Response(null, { status: 400 });

		const text = await ctx.ocr.scan(body.id);
		if (text === null) return new Response(null, { status: 404 });
		if (text.trim() === "") return new Response(null, { status: 204 });
		return Response.json({ text });
	}
	```

3. Call the Function from a signed-in app page. Pass the file ID returned by Files as `fileId`.

	```js
	const result = await miniapp.functions.call("scan", { id: fileId });
	output.textContent = result.status === 200 ? result.data.text : "No text found.";
	```

Upload a small image with a word you can recognize and check that it appears in the page. A file the current user cannot read returns `404` in this example. See [the Function client](../functions.md#call-a-function-from-a-page) for HTTP errors and typed responses.

With no language argument, the scan uses the installation default, usually `eng`. To read Spanish and English in the same file, pass `{ language: "spa+eng" }` when both models are installed.

## Read a page range

Use the same grant, actor and file ID. Pass a range to get a versioned report. The string overload still returns plain text.

```ts
const report = await ctx.ocr.scan({ id: fileId, first: 70, last: 71 }, { language: "spa+eng" });
if (!report) return new Response(null, { status: 404 });
return Response.json(report);
```

A version 1 report includes `total` and `pages`. Each page has a one-based `page`, a `method` of `native` or `ocr`, a `status` of `ok` or `empty`, and `text`. A failed range raises an error. Save the last confirmed page before moving on. Each inclusive range covers at most 32 pages. The final range stops at the last page. A starting page outside the document fails. PDF input can contain up to 1,000 pages. The report must fit in 512 KiB, including JSON. Use a smaller range for dense pages.

For DOCX, PPTX, XLSX, ODT, ODS, ODP, EPUB, RTF and CSV, use the standard MIME type and the range overload. Page 1 contains the native Markdown. The following pages correspond to embedded images in extraction order. Page 2 scans the first image. The extractor accepts up to 32 embedded images of at most 16 MiB each. Unsupported embedded image formats fail the operation. The installation needs `konae-extract` on PATH or an absolute path in `KONAE_EXTRACT_BIN`. Build the helper with `cargo build --locked --release --manifest-path kernel-rs/processing/office/Cargo.toml`. Use the OCR sidecar with networking disabled when processing untrusted files.

## Scan files from a device or mailbox

For a file version from a device or an IMAP mailbox, use a [File intake Function](../file-intake.md#process-a-version-with-a-function) and pass its `versionId` to `ctx.ocr.scan`. For an [email event](../file-intake.md#declare-the-email-trigger-in-the-app), pass an ID from `email.attachments`. The grant limits each scan to the file or attachments of the current event. Complete OCR before the first Server Action. See [what each await guarantees](../functions.md#what-each-await-guarantees) before you combine scanning, file writes, and row updates.

An app export carries the Function, its grants, and the app's data. Install a compatible Functions runner and OCR adapter at the destination before importing. If publication or import reports that the OCR adapter could not confirm the scan operation, ask the installation operator to check the adapter and the models for the configured default language. See [OCR setup](../operate.md#configure-documents-ocr-ftps-and-app-mcp).

The [Knowledge base example](../../examples/knowledge-base/README.md) saves scanned text as Markdown and records it in a searchable row.

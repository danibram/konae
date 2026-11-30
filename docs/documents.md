# Issue a PDF document

Documents turns one row into a PDF that only the accounts your app chooses can download. A mutation freezes the row, and the Kernel renders it with Typst.

Pick Documents when a row must become a private PDF that keeps the values it had when issued, such as an invoice or a certificate. Do not store such a PDF as a public Files upload. [What Konae offers](./what-konae-offers.md#send-things-out-of-the-app) compares the ways an app sends things out.

## Before you start

- Turn on `actions` and `auth`, then turn on `documents`. [Turn on an app module](./guides/manage-modules.md#turn-on-an-app-module) shows how.
- The operator must make Typst 0.14.2 available to the Kernel before the app uses Documents. The Konae and standalone Kernel images include it. For a native installation or `konae dev`, see [Renderer setup and limits](#renderer-setup-and-limits).

## Declare the issue and the download

A document needs two Server Actions in `app/actions.json`.

- An authenticated mutation with an `issue` declaration. Its `issue.key` names a string input binding, the stable issue key. Its `snapshot` names the columns to freeze, and its `template` is the Typst source.
- An authenticated query that decides who may download the PDF. It binds the actor and a string input named `issueKey`, and the mutation's `issue.download` names it.

```json
{
  "documents.issue": {
    "kind": "mutation",
    "access": "authenticated",
    "statement": "UPDATE invoices SET issued=1 WHERE id=? AND owner_id=?",
    "bindings": [
      {"source":"input","key":"id","type":"string"},
      {"source":"actor","field":"id"}
    ],
    "guard": "This invoice is unavailable.",
    "issue": {
      "key": "id",
      "download": "documents.read",
      "snapshot": ["id", "total"],
      "template": "#set page(paper: \"a4\")\n#text(issue.id)\n#text(str(issue.total))",
      "resources": {},
      "typstVersion": "0.14.2"
    }
  },
  "documents.read": {
    "kind": "query",
    "access": "authenticated",
    "statement": "SELECT id FROM invoices WHERE id=? AND owner_id=? LIMIT 1",
    "bindings": [
      {"source":"input","key":"issueKey","type":"string"},
      {"source":"actor","field":"id"}
    ]
  }
}
```

The page issues the document by calling the mutation through the app's Server Actions. Functions, Call continuations and File intake consumers refuse actions that declare a document issue. Check row authority in the mutation's statement too, as `owner_id=?` does here.

## How an issue works

The Kernel renders the PDF after the mutation commits. You do not write a `RETURNING` clause. The Kernel adds the declared snapshot columns to its own `RETURNING` clause. The mutation must change exactly one row. Those returned values become the immutable `issue` object in the template.

- **The key.** It accepts letters, digits, `-`, `_`, `.` and `~`, up to 200 characters. Reusing a key with identical inputs keeps the existing issue. Reusing it with different inputs fails the mutation.
- **The snapshot.** It names 1 to 32 returned columns.
- **The template.** It is at most 64 KiB, and `typstVersion` must be `0.14.2`.
- **Resources.** Each one has a relative path and a value of at most 256 KiB. A value is UTF-8 text, or `base64:<standard-base64>` for binary assets such as fonts.

The issue record, its snapshot, its template, its resource text, its download query and the Typst version stay in the app database. The PDF goes into the app's shared blob store, so a normal export and import carry it with the app.

## Verify a PDF on the app

1. **Add the two actions.** Put them inside the `actions` map of `app/actions.json` with `version: 1`. Use an invoice row owned by a test account.
2. **Issue the document.** Sign in as that account on `konae dev` or the published app, then invoke `documents.issue` through the app's Server Actions.
3. **Download it.** Open `/_konae/documents/<issue-key>` on the app's address. Include the app base path if it uses a path address. Wait for the render before checking for a `200` PDF.
4. **Check the rule.** Open the same URL as a different signed-in account. Expect `404` if the download query finds no row for that account.

The Kernel runs the pinned query under the app's shared database lock. A pending or missing issue also returns `404`, and a signed-out request returns `401`.

## Renderer setup and limits

The Konae and standalone Kernel images include Typst 0.14.2. For a native installation, put that version of `typst` on the Kernel's `PATH` or set `KONAE_DOCUMENTS_TYPST_BIN` to its executable path. Startup checks the executable and version when a served app has Documents enabled. For `konae dev`, put Typst 0.14.2 on `PATH`. Run `typst --version` in the same environment that starts the Kernel.

The Kernel renders at most two documents at a time per installation and one per app. An app can queue up to 1,000 unfinished issues.

| Limit | Value |
| --- | --- |
| Wall clock per render | 30 seconds |
| CPU per render | 30 seconds |
| Typst memory | 1 GiB, an address-space limit on Linux and RSS polling on macOS |
| Frozen input per render | 2 MiB |
| Renderer logs per render | 64 KiB |
| PDF size | 10 MiB |

The app's shared Files per-file limit and total quota apply to the stored PDF. The Kernel supplies the render inputs in a private temporary folder and sets it as Typst's project root. The Kernel stores the template, resources, issue snapshot, named read query, release ID and Typst version with the issue.

## Move issued PDFs

Export the app folder and import it on another Kernel to move issued PDFs and pending renders. The destination needs the same Typst version before it can resume render work.

## Read next

- [Server Actions](./server-actions.md)
- [Manage app modules](./guides/manage-modules.md)
- [Take the app elsewhere](./guides/take-the-app-elsewhere.md)
- [What Konae offers](./what-konae-offers.md#send-things-out-of-the-app)

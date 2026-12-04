# Knowledge base

This Konae app keeps the original Markdown bytes in Files. A SQLite row makes the note easy to find and points back to the file. The search Action reads the notes that belong to the signed-in user.

Copy this folder before running `konae dev --dir <copy>`. Set up a compatible runner using [Server functions](../../docs/functions.md#add-a-function). The [module guide](../../docs/guides/manage-modules.md) covers app accounts. Run the app on disk or configure the [S3 file store](../../docs/operate.md) on the installation.

Use **Import Markdown folder** to copy notes from an existing vault, such as the `notes` directory in `org-mode-web-2`. Subfolders keep their relative paths. Then open a note, edit its Markdown and save. Use **Search notes** to look for a phrase in a path or the note text.

Use **Upload a PDF or image** to keep the original in `documents`. Leave the OCR checkbox off to store the file alone. With it on, the Function reads the original through OCR and saves a Markdown file in the same folder. It records the original file ID in the search row. Poppler and Tesseract run on the installation.

A save creates a new file version and moves the note's row to it. Earlier bytes remain in Files and count toward its quota. A deployment export carries the files, paths, accounts and rules. The destination Kernel builds the search index from the rows.

The page calls the scan Function through [the typed browser client](../../docs/functions.md#call-a-function-from-a-page). A successful scan returns the Markdown path and file ID. A 204 means the document contained no readable text.

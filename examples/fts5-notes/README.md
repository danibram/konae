# Fieldnotes

Fieldnotes is a shared Markdown notebook for testing Konae's FTS5 module. The sidebar lists your notes. Select a note to edit it or open a reading view. Search matches words in the title and body, including text that omits accents. Anyone who opens the demo can read and edit its notes.

Use the CLI and Kernel from this checkout. Copy this folder, configure a [Functions runner](../../docs/operate.md#typescript-function-workers) and run `konae dev --dir <copy>`. Open the app link printed by the CLI. The notebook starts with four sample notes. Search for `salinity`, `coastal maps` or `cancion`. Save a note with a new word and search for it to see the index update.

**This example deletes all notes at the start of every UTC hour on a running Deployment.** The cron is `0 * * * *`. The timer is paused in `konae dev`. Stop dev, run `konae test schedule cron:clear-notes-hourly --dir <copy>`, then start dev again. Repeat your search. The notebook and its search results stay empty after a reload. Start with a fresh copy for another run with the sample notes.

The index declaration lives in [app/search.json](app/search.json). The search Action joins matching FTS5 rows to the notes table and ranks the results. The [Search app data guide](../../docs/guides/manage-modules.md#search-app-data) explains how to set up the same index in another app.

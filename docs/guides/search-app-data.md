# Search app data

Use the `search` module to find words in app rows. For example, index note titles and bodies so people can look up their notes. Konae uses SQLite FTS5 and updates the index when the source rows change. To list public pages in web search engines, [configure `seo`](./manage-modules.md#configure-search-listing).

## Set up an index

1. **Check the table.** In `app/schema.sql`, give the table a single `INTEGER PRIMARY KEY` in a rowid table. This example uses `notes(id, owner_id, title, body)`.
2. **Enable the modules.** For `konae dev` or a first CLI publish, set `actions` and `search` to `{ "on": true }` under `modules` in `konae.json`. For a published app, turn on **Server Actions** and **Search app data** under **App settings > Modules**. Over MCP, use [`module_set` and `modules_read`](./manage-modules.md#read-and-change-a-module). The private notes example also needs `auth`.
3. **Choose the columns.** In the editor, go to **App settings > Modules > Search app data > Choose searchable columns**. Select the `notes` table, check `title` and `body`, and select **Save search indexes**. In an app folder, save the same declaration as `app/search.json`.

```json
{
	"version": 1,
	"indexes": {
		"notes": { "table": "notes", "key": "id", "columns": ["title", "body"] }
	}
}
```

You can also save `search.json` through `project_sources_save`. Read it back with `project_sources_read`. The editor can save the declaration before the first publish. On that publish, Konae enables `search` when the app declares an index and leaves the module state unspecified.

Konae allows up to 32 indexes per app, one per table. Choose up to 16 distinct columns per index.

## Query private notes

Add `notes.search` to the `actions` object in `app/actions.json`. An index named `notes` is available as `__konae_fts_notes`. Join it to the original table on the primary key. Use the signed-in actor's ID to filter the source rows.

```json
"notes.search": {
	"kind": "query",
	"access": "authenticated",
	"statement": "SELECT notes.id, notes.title FROM notes JOIN __konae_fts_notes ON __konae_fts_notes.rowid = notes.id WHERE __konae_fts_notes MATCH ?1 AND notes.owner_id = ?2 ORDER BY bm25(__konae_fts_notes), notes.id LIMIT 20",
	"bindings": [
		{ "source": "input", "key": "terms", "type": "string", "maxLength": 256 },
		{ "source": "actor", "field": "id" }
	]
}
```

`MATCH` reads FTS5 query syntax. For a plain search box, trim the input, skip empty searches, and quote the phrase so punctuation is treated as text. Double any quotes the user entered.

```js
const phrase = searchBox.value.trim();
if (phrase) {
	const terms = '"' + phrase.replaceAll('"', '""') + '"';
	const rows = await miniapp.actions.call("notes.search", { terms });
	renderResults(rows);
}
```

## Check the results

1. Open the editor preview or run `konae dev`. Sign in, save a note containing `canción`, and search for `cancion`. The note should appear because the index ignores accents in this match.
2. Edit the note to remove that word and repeat the search. The note should disappear. Save a matching note under a second account and check that the first account cannot find it.
3. Publish to apply the index to the Deployment. Repeat the search on the app's address. Over MCP, check the published declaration under `modules.search.current.indexes` in `modules_read`.

To remove an index, remove its references from Server Actions and publish the updated declaration. The original rows stay in place. To switch the module off, first publish Actions that no longer use search indexes. An export carries the declaration and rows so the destination Kernel can rebuild the indexes.

Use the [trail catalog](../../examples/trail-catalog/README.md) to try the index with three fixed routes. Search for `bosque` to see two routes and `costa` for one. For an editable notebook with an hourly reset, follow [Fieldnotes](../../examples/fts5-notes/README.md).

## Read next

- [Add a Server Action](./add-a-server-action.md)
- [Manage app modules](./manage-modules.md)

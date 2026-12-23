# Make your first app from the editor

Build a shared packing list, publish it and check that another person can see the items you add.

## Before you start

[Sign in as an owner](#sign-in-to-the-editor) at your installation's editor.

| Installation | Editor | First visit |
| --- | --- | --- |
| konae.es | [app.konae.es](https://app.konae.es) | [Request an invitation](https://konae.app/p/invitation/) and use its code to create your account. |
| [Docker quickstart](../../README.md#run-it-in-docker) | `http://localhost:8787` | Use your setup key to create the first owner. |
| Local checkout | `http://localhost:4173` | Run `bun run dev:local`. |
| Local Compose setup | `http://app.localhost:8080` | Run `scripts/dev-compose.sh up --build`. |
| Another installation with `KONAE_DOMAIN` | `https://app.<domain>` | Ask the operator for an invitation. |

To describe the app to the build agent, bring an Anthropic, OpenAI or OpenRouter API key. The provider bills your account. To try the app without a key, use the template in step 1.

## Steps

1. Press **New project**. Under [App design](../design-system.md#variants), choose **Neutral** or **Refugio**. You can change the **Accent** color with any [app design](../design-system.md#in-published-apps). Choose how to start.
    - To describe the app, enter "Make a shared packing list where anyone with the link can add items and tick them off" under **What should it do?** Press **Create**.
    - To use a template, choose **Start from a template instead** > **Shared list**. Press **Create** and skip to step 4.

2. In **Describe**, press **Connect a model**. Follow the provider link to get a key if needed. Paste the key and press **Save**, then **Send**.
3. Review the proposal. If the Validation Gate refuses it, ask the agent to fix the problem the message describes. [What the Gate refuses](#what-the-gate-refuses) explains the checks.
4. In **Preview**, add "Tent" and tick it off. If you're reviewing a proposal, press **Apply** to keep the change or **Discard** to drop it. Publishing leaves test items out of the live list.
5. Press **Deploy**. For this shared list, choose **Public** only if anyone with the link may edit it. Choose who can create an account and confirm the deployment.
6. Press **Open the app** to visit the published address. If you chose **Private**, sign in with an app account. Use **Invite yourself** if the dialog offers it.

## Check it worked

Add "Sleeping bag" at the published address. Reload the page and check that the item remains. For a public list, open the link in a second browser and tick it off there. Reload the first browser to see the change.

On the project list, look under **Published** for the same address. In the editor, **Changes not deployed** means the draft differs from the published app. Deploy again when you want people to see those changes.

If you also use MCP, check the release receipt with `release_read` and the live address with `project_inspect`. Use `project_sources_read` to verify a `project_sources_save` call.

## Sign in to the editor

Under `bun run dev:local`, the editor signs you in as `dev@konae.local` and opens Projects. An existing owner session stays signed in. Run `KONAE_DEV_AUTO_LOGIN=0 bun run dev:local` to test manual sign-in.

Elsewhere the editor opens on the owner sign-in page. Sign in, or press **Create owner account**.

- The first owner of an installation gives the setup key. A local install fills it in.
- Every later owner needs an invitation code from the operator. [Add a second owner](./add-a-second-owner.md) shows how the operator makes one.
- When the installation requires email verification, signup asks for the email first. The link in the email opens a password form, then returns you to Projects.

A Deploy dialog opened while signed out shows **Sign in to deploy** and returns to the app afterwards.

## More on each step

**New project.** A sentence with no template starts as a private list titled with the project's name, with your sentence at the top and on its card. Each template runs as it is. Your sentence waits in **Describe** until you send it, even if you leave or reload. The name comes from your first words when you leave it empty.

**The model key.** The key stays in this browser. The installation does not proxy model calls or provide a key. If you started from a template, write a sentence in the prompt box before you press **Send**.

**Preview.** A proposal runs against candidate rows, uploaded files and actor state. **Discard** drops that candidate state.

**Deploy.** Once the app is published the button reads **Deploy changes**. The dialog is headed **Deploy** and the app's name, and lists the address, who can open the app and what people can do. It preselects Invitation only. Choose **Open** there if anyone may create an app account. When something blocks the release, the dialog shows the fix and keeps its Deploy button off. Later, change who can open the app in **Settings > Access > Rules** and who can create an account in **Settings > Access > Sign-in**. [Find an app setting](./find-a-setting.md) lists every option and when it applies.

**A deploy that deletes data.** When a republish removes a table or a column from the published database, or changes a column's type, a dialog titled **This publish deletes data** lists what goes. **Keep the data** publishes nothing. **Publish and delete** applies it.

**Inviting people.** **Invite people** opens Settings > Access > Users with the cursor in the invite field. On `bun run dev:local` no email leaves the machine. The invite receipt prints the invitation link, and the development mailbox sits under the configured data directory.

## What the Gate refuses

The Gate checks a change before Apply. Its summary lists only the checks it ran. A refusal shows its code, the detail and the fix, then counts any other errors. The Gate refuses a change when:

- the schema is not valid;
- a Server Action's SQL does not run against the schema;
- a query reads rows without a `LIMIT`;
- every page is a whole document that loads no script, so the app's entrypoint, `app.js`, `src/main.ts` or `src/main.tsx`, never runs.

When the preview's test database lacks a table or column the change declares, the Gate reports `PREVIEW_BEHIND`. It names the difference, says the row checks were skipped, and says where to try the change instead.

The Gate does not check that every file a page names exists. A missing file fails at build or release, so check each path you write.

## Data and republishing

Open **Data** to browse the test rows in this browser. Once you publish, Data opens **Live app** by default. Switch to **Test rows in this browser** to try a change first. Switching databases closes the SQL tabs and clears their history.

- In **Rows**, choose a table and click a column heading to sort. **Filter** searches the whole table. Click **CSV** to download the whole table in the current sort order. With a filter, the download includes every matching row across pages. Konae reads each page in turn, so edits made during the download can affect the file. The menu also offers the current page as CSV or JSON and the database as a SQLite file.
- Click a cell and press Enter to stage an edit. **Save changes** or **Save to live app** writes all staged edits together. If another edit changed one of those cells, discard your edits and refresh before trying again. Insert and delete have their own confirmation buttons.
- **Open in SQL** opens a new query with the current filter, sort order and page. Select part of a query to run only that part. Ctrl+Enter or Cmd+Enter runs the selection or the whole query. Click **CSV** above the results to save those rows as CSV or JSON without running the statement again. The tabs and history stay open when you return to Rows.
- **Schema** lists columns, indexes and foreign keys. **Backups** lets you create and restore snapshots.

When the agent asks to run a query, check the database and SQL before choosing **Allow**. The result opens in **Private query results**. Choose **Keep private** or press Escape to close it without sending any rows to the model. To share a whole row, select its number and **All columns**. To share one column, select its heading and **All rows**. You can also select just the rows and columns you need. **Review selection** shows the field names and values before you choose **Share with model**. The conversation may retain what you share.

`schema.sql` is the only model of the database. A publish changes the published database to match it, and asks before it deletes a table or a column. The preview keeps its own test rows and does not change a table it already has, so try a changed table on the published app or with `konae dev`. A republish keeps the app's URL and database, and stops serving files the new artifact no longer holds.

**Settings > Access > Rules** holds who can open the app and who can run each action. On a published app, making it private or public applies at once. The rules for each action are part of the saved draft and reach the published app with the next deploy. Who can read uploaded files is an option of File storage, in **Settings > Features**, and applies to the published app at once. The **Test as** selector above the preview offers **Signed out**, **Alice** and **Bob**. The preview does not enforce private visibility. It starts with Alice signed in when the selected actor requires an app session. A published app uses its own accounts.

## What the preview cannot show

The editor preview is not a Deployment. It applies no Content Security Policy, so inline handlers and fetches to other origins run there, and a published app refuses them. The preview also lacks these, so try them on `konae dev` or on the published app:

- HTTP routes, an `http` block on an anonymous action
- the schedule timer
- notice email, from `notify`
- calls to other services, from `kind: call`
- the Usage store
- Google sign-in
- programmatic fetches of local saved assets, and runtime-created URLs that point to them
- the installation's file limit. The preview refuses a file over 2 MiB. `konae dev` and a Deployment refuse at `KONAE_FILE_MAX_BYTES`, 2 MiB unless the operator raised it.

[Preview and Deployment differences](../divergences.md) has the full list.

## Take it with you

**Export**, under **More** in the top bar, downloads the app folder as a tar with the published app's database, accounts and files. [Take the app elsewhere](./take-the-app-elsewhere.md) runs it on another machine. **Settings > Move the app** has the same export and an import of an exported folder.

## Read next

- [Add a Server Action](./add-a-server-action.md)
- [Invite people](./invite-people.md)
- [Edit the same app's files with the CLI](./edit-files-with-the-cli.md)
- [The Validation Gate and the Kernel](../gate-and-kernel.md)
- [Preview and Deployment differences](../divergences.md)

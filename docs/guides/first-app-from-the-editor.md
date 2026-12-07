# Make your first app from the editor

Describe an app in plain words, apply the change the Validation Gate lets through, deploy it and open its address. You write no code.

## Before you start

You need two things.

- **The editor, signed in.** The editor belongs to an installation, and the steps are the same on each. [Sign in to the editor](#sign-in-to-the-editor) covers the first visit.
    - On konae.es it is `https://app.konae.es`. [Request an invitation](https://konae.app/p/invitation/) first, because a new owner account there needs its code.
    - On your own installation started with the README's [`docker run`](../../README.md#run-it-in-docker), it is `http://localhost:8787`, and the setup key you chose creates the first owner.
    - From a checkout, it is `http://localhost:4173` after `bun run dev:local` and `http://app.localhost:8080` under `scripts/dev-compose.sh up --build`.
    - On another installation with `KONAE_DOMAIN` set, it is `https://app.<domain>`.
- **A model key.** The build agent needs an API key from Anthropic, OpenAI or OpenRouter. The provider bills the key's account. Step 2 says where to get one.

## Steps

1. **Create a project.** On the project list, press **New project**. Under **What should it do?**, write a sentence about the app, or open **Start from a template instead** and pick one. The name is optional.
2. **Connect a model.** In the conversation panel, press **Connect a model** and paste your key. The dialog links to the provider's page where you create one. Save, then press **Send** to send your sentence to the build agent.
3. **Read the proposal.** The agent proposes a change. Preview shows it with test rows. Read the Gate result before you apply. If the Gate refuses, it shows what is wrong and how to fix it. [What the Gate refuses](#what-the-gate-refuses) lists the rules.
4. **Apply it.** Press **Apply**, then try the app in the preview. Ask for more changes in the same panel and apply each one. **Discard** drops a proposal and leaves the preview as it was.
5. **Deploy.** Press **Deploy** in the top bar. Choose **Public** (anyone can open the app) or **Private** (only people with an app account). Then choose who can create an account. Confirm with **Deploy public** or **Deploy private**.
6. **Open the app.** The dialog shows the Deployment URL and **Open the app**. Open it and use one feature that saves or shows a row.

A private app asks for an app account first. If the app has none yet, the dialog offers **Invite yourself**, which invites your owner email in one press.

## Check it worked

Check the app through the same door you used to change it, before you tell anyone it works.

- On the project list, the card moves under **Published** and shows the app's address. Open it and use one feature that reads or writes a row.
- In the editor's top bar, **Changes not deployed** appears while your files, a rule in Access, or who can open the app differ from the published app. A deploy clears it.
- Over MCP, `release_read` returns the receipt for the `projectId` and `planId` you applied. Use `project_inspect` for the live Deployment and its URL.
- `project_sources_read` reads back what `project_sources_save` did to the files.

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

**Deploy.** Once the app is published the button reads **Deploy changes**. The dialog is headed **Deploy** and the app's name, and lists the address, who can open the app and what people can do. It preselects Open signup for a public app and Invitation only for a private one. When something blocks the release, the dialog shows the fix and keeps its Deploy button off. Later, change who can open the app in Access > Rules and who can create an account in Access > Users.

**A deploy that deletes data.** When a republish removes a table or a column from the published database, or changes a column's type, a dialog titled **This publish deletes data** lists what goes. **Keep the data** publishes nothing. **Publish and delete** applies it.

**Inviting people.** **Invite people** opens Access > Users with the cursor in the invite field. On `bun run dev:local` no email leaves the machine. The invite receipt prints the invitation link, and the development mailbox sits under the configured data directory.

## What the Gate refuses

The Gate checks a change before Apply. Its summary lists only the checks it ran. A refusal shows its code, the detail and the fix, then counts any other errors. The Gate refuses a change when:

- the schema is not valid;
- a Server Action's SQL does not run against the schema;
- a query reads rows without a `LIMIT`;
- every page is a whole document that loads no script, so the app's entrypoint, `app.js`, `src/main.ts` or `src/main.tsx`, never runs.

When the preview's test database lacks a table or column the change declares, the Gate reports `PREVIEW_BEHIND`. It names the difference, says the row checks were skipped, and says where to try the change instead.

The Gate does not check that every file a page names exists. A missing file fails at build or release, so check each path you write.

## Data and republishing

Data shows the published app's live rows once the app is published, and this browser's test rows before that. Use it to switch between the two, browse and edit rows, run SQL, and make and restore backups.

`schema.sql` is the only model of the database. A publish changes the published database to match it, and asks before it deletes a table or a column. The preview keeps its own test rows and does not change a table it already has, so try a changed table on the published app or with `konae dev`. A republish keeps the app's URL and database, and stops serving files the new artifact no longer holds.

Access > Rules holds who can open the app, who can read uploaded files and who can run each action. A change there is part of the saved draft and reaches the published app with the next deploy. Its **Preview as** selector offers **Signed out**, **Signed in as Alice** and **Signed in as Bob**. The preview does not enforce private visibility. It starts with Alice signed in when the selected actor requires an app session. A published app uses its own accounts.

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

**Export**, under **More** in the top bar, downloads the app folder as a tar with the published app's database, accounts and files. [Take the app elsewhere](./take-the-app-elsewhere.md) runs it on another machine. App settings, also under **More**, holds the app's addresses, its contact email, maintenance and an import of an exported folder.

## Read next

- [Add a Server Action](./add-a-server-action.md)
- [Invite people](./invite-people.md)
- [Edit the same app's files with the CLI](./edit-files-with-the-cli.md)
- [The Validation Gate and the Kernel](../gate-and-kernel.md)
- [Preview and Deployment differences](../divergences.md)

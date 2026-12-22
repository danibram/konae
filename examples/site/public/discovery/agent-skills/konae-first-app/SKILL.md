---
name: konae-first-app
description: Create a local task list with the Konae CLI and check that it saves a task before sharing it.
---

# Run a first Konae app

Use this skill when someone wants a working task list on their own machine.
The local run needs no account.

1. Check that `konae` is on the path. The [CLI guide](https://konae.es/docs/guides/edit-files-with-the-cli) explains how to install it.
2. Choose an empty directory for the app. Keep existing projects intact.
3. Run these commands from its parent directory.

   ```sh
   konae init --dir my-tasks --name "My tasks" --template tasks
   konae dev --dir my-tasks
   ```

4. Open the app URL that the CLI prints. Add a task, reload the page and check that the task is still there.
5. For a change to the list, edit the files in `my-tasks/app/`. Check the result in the same local app. If a check fails, report its message and the file that needs a change.

Give the user the folder path and local URL. Publishing makes a separate deployment. Ask which installation and who should have access before publishing.

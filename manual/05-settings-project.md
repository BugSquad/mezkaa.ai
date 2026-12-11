# Settings — Project

This page covers the settings of one project: its components, the config file each component keeps, and the check commands Mezkaa runs to decide a ticket is done. It also shows how to regenerate a brief and how to remove a project. [Settings — General](04-settings-general.md) covers what applies to every project.

## Open the project's settings

1. Select the project's tab. If the tab is hidden, click **＋** at the right end of the tabs and pick the project.
2. Click **Settings** in the sidebar.
3. Click the second segment at the top. It carries the project's name, for example **Tidepool**. **General** is the first segment.

The segment is off when no project tab is selected, because the **All** tab has no project of its own.

## The component list

The project's settings open on its component list. Each component has a row with:

- its label and its folder path;
- two marks: `config ✓` or `no config`, and `brief ✓` or `no brief`;
- a **Generate brief** button, which reads **Regenerate brief** when the component has a brief already;
- an **Open config** button.

![The component list of a project](images/05-settings-project-components.png)

### Generate or regenerate a brief

Click **Generate brief** or **Regenerate brief** on a component's row. The init step on the [Create a project](03-create-project.md#the-init-step-generate-each-components-brief) page explains what the brief holds, what the three stages are, what you see while it runs, and when to regenerate. The button is off while a run or another brief is busy, and its tooltip says why.

## Project config

Click **Open config** on a component's row. The page changes to that component's config. At the top, **← Tidepool** returns to the list. The bar under it reads `<component> · Config` and has a **Save config** button. Your changes stay in the page until you click **Save config**. A short message next to the button says `Saved.` or why it could not save. Mezkaa writes them to the component's `.mezkaa/config.toml`, which is the source of truth for the component.

![A component's config](images/05-settings-project-config.png)

The first section is **Project config**:

- **Name** is the component's label in Mezkaa.
- **Path** is the component's folder. The **↗** button opens the folder in Finder.

Below it, **Stories from Trello** lets you pick a Trello board and import its cards as tickets. It needs a Trello connection from **Integrations** in General; without one, the section says so. See [Settings — General](04-settings-general.md#integrations).

## Checks

The **Checks** section holds the commands that decide whether a ticket is done. Mezkaa runs them in each ticket's worktree after the engine finishes, and a ticket is done only when they all pass. The engine's claim that it finished never counts.

![The Checks section of a component's config](images/05-settings-project-checks.png)

1. Type the commands in **Commands (one per line)**. Each line is one command.
2. Set **Time limit per command (minutes)**. The default is 20.
3. Click **Save config** in the bar at the top.

When the list is empty, Mezkaa shows what it found in the folder, as `<what it found> → <command>`. Click **Use these** to copy them into the box. The table of what it looks for is on the [Create a project](03-create-project.md#suggested-check-commands) page. When it finds nothing, the section says so, and you type the build and test commands yourself.

Pick commands that fail when the code is broken: a build and the project's tests. A command that always succeeds would let a broken ticket count as done.

## Advanced

Under **Advanced**, a folded section has three more settings.

- **Engine roles (this project)** overrides the global roles for this project only. Each role is a drop-down that starts on `Use global (<engine>)`. **Implementers** and **Reviewers** are check boxes, with `Use global` ticked until you untick it. The roles are explained in [Concepts](02-concepts.md#roles). For the global roles, see [Settings — General](04-settings-general.md#engine-roles).
- **Setup commands (run once in a fresh worktree)** lists commands Mezkaa runs once in each new worktree, one per line.
- **Files to copy into each worktree** lists files to copy into each new worktree, one per line.

## Remove a project

At the bottom of the component list, click **Remove project…** and confirm in the box that opens. Mezkaa asks `Remove "<name>" from Mezkaa?` and says that the project's folders, tickets and branches stay on disk. Removing forgets the project and touches none of its files. Its chats stay in Chat, archived and without a project. To add it back, click **＋ New Project** and pick the same folders. A component with a config file is adopted as it is.

The button is off, with a tooltip, while a run is going (`Stop the run first`) or a brief is being generated (`Wait for the brief to finish`). Mezkaa also refuses while a Trello import is in progress.

Next: [Tickets and the Board](06-tickets-board.md).

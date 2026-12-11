# Create a project

This page shows how to add a project to Mezkaa from code you already have, and how to run the init step that follows: Mezkaa suggests check commands, and you generate a brief for each component. When you finish, the project has its own tab, a key for its tickets, and a brief that every run on it reads first.

A project is one or more components. A component is a folder you pick, usually one git repository. The example here is a project called Tidepool with one component at `/Users/Shared/tidepool`. To start from an idea instead of code, see [Chat with Mohawer](10-chat-mohawer.md).

## Open the wizard

Click **＋ New Project** at the top of the sidebar. When the sidebar is collapsed, the button shows only **＋**. The ＋ in the project tabs is a different control: it reopens a project tab you hid.

The wizard is a dialog titled **New Project**. It says **Step 1 of 3**, **Step 2 of 3** or **Step 3 of 3** at its top. **Next**, **Back** and **Cancel** sit at the bottom.

## Step 1: project type and name

1. Choose a **Project type**: `coding` or `content creating`. Choose `coding` for a software project. Only `coding` asks for the build and check settings in step 2.
2. Type a **Project name**, for example `Tidepool`.
3. Click **Next**. The button stays off until the name is not empty.

![Step 1 of the New Project wizard](images/03-create-project-step1.png)

### The project key

You do not set a key. Mezkaa takes it from the name: the first four letters and digits, in capitals. `Tidepool` gives `TIDE`. A name with no letters or digits gives `PROJ`. Mezkaa stores the key when it first needs it and does not work it out again.

Every ticket id starts with the key and a number: `TIDE-12`. A ticket split into phases gets ids such as `TIDE-12-P1`. The numbers count up for the whole project.

## Step 2: components

1. Click **+ Add component…**. A folder picker opens. Pick the component's folder.
2. Mezkaa looks in the folder. If it has no `.mezkaa/config.toml`, the component shows the fields below. If it has one, the component shows `adopts existing .mezkaa/config.toml` and nothing else. Mezkaa leaves an adopted folder untouched.
3. Fill in the fields for each new component (see the table).
4. Add more components the same way. **Remove** drops one from the list. You cannot add the same folder twice.
5. Click **Next**. The button stays off until there is at least one component.

![Step 2: a component added](images/03-create-project-step2.png)

| Field | What it is | Choices and default |
| --- | --- | --- |
| **Label** | The component's name in Mezkaa. | The folder's name. |
| **Platform** | What kind of app this is. | `android`, `ios`, `mobile`, `web`, `desktop`, `backend`. Default `backend`. `mobile` covers cross-platform mobile apps such as Flutter. |
| **Runner** | How the app is run for checks that need it. | The same list plus `none`. Default `backend`. |
| **Build command** | An optional command that builds the app. | Empty. |
| **UI driver** | The tool for driving the app's UI. | `maestro`, `playwright`, `none`. Default `none`. |
| **Check commands (one per line)** | The commands Mezkaa runs to decide a ticket is done. | Suggested for you, see below. |

For a `content creating` project, a new component shows only **Label**.

### Suggested check commands

Mezkaa runs the check commands in each ticket's worktree after the engine finishes. A ticket is done only when they all pass. The engine's own claim does not count.

When you add a folder with no config, Mezkaa looks for known project files and fills **Check commands** with what it finds. A line under the box says `Found:` and names what it saw. Mezkaa only reads the folder. It changes nothing, and it never builds a command from text inside your files: it uses a fixed command per kind of project.

| Mezkaa finds | It suggests |
| --- | --- |
| `Package.swift` in the folder | `swift build` and `swift test` |
| `Package.swift` in a subfolder (up to five) | `swift test --package-path <folder>` |
| `Cargo.toml` in the folder | `cargo test` |
| `Cargo.toml` in a subfolder (up to five, when the folder has none) | `cargo test --manifest-path <folder>/Cargo.toml` |
| `go.mod` | `go build ./...` and `go test ./...` |
| `gradlew` | `./gradlew build` |
| `pubspec.yaml` | `flutter analyze` and `flutter test` |
| a `build` script in `package.json` | `<manager> run build` |
| a `test` script in `package.json` | `<manager> test` |

For `package.json`, the manager is `pnpm`, `yarn` or `bun` when the folder has that tool's lock file, and `npm` otherwise. A `test` script that only says "no test specified" is not suggested.

If Mezkaa finds nothing, the line under the box says you can fill the commands in later. Edit the list as you like: one command per line. You can also change it later in the component's config, which [Settings — Project](05-settings-project.md#checks) covers.

## Step 3: review and create

The last step lists the project's name and type, and each component with its path. Each component is marked `new` or `adopt`.

1. Check the list. Click **Back** to change anything.
2. Click **Create**.

![Step 3: the review](images/03-create-project-step3.png)

For each new component, Mezkaa writes `.mezkaa/config.toml` and makes an empty `.mezkaa/stories/` folder. Then it registers the project. The project opens as the last tab, and that tab becomes active. In the example, the tab **Tidepool** appears.

If something is wrong, for example two components with the same path, the wizard shows the reason in a red box and creates nothing.

## The init step: generate each component's brief

A new project has no brief yet. The brief is a file at `.mezkaa/MEZKAA.md` in the component's folder: a short, durable description of the component that every engine reads before it works. Generating it is the init step. Do it once for each component; every run then reads it.

The brief has these sections, in this order:

- Header
- Tech stack & platform
- Build / run / test commands
- Architecture overview
- Where the UI lives
- Conventions & patterns to follow
- Gotchas / pitfalls
- Key references

Mezkaa adds a footer that names the engines that made it and the time. Mezkaa puts the brief at the top of the prompt for runs on that component, and the Roadmap uses it when it studies the component.

### Generate a brief

1. Open the project's tab. Click **Settings** in the sidebar, then the segment named after the project, next to **General**. See [Settings — Project](05-settings-project.md).
2. Find the component in the list. Its marks say `brief ✓` or `no brief`.
3. Click **Generate brief**. It is **Regenerate brief** when the component already has one.

The button is off while another run or brief is busy. Its tooltip says why, for example `Wait for the brief to finish`.

### What you see while it runs

Mezkaa checks first that an engine is signed in. It uses the engines named in **Engine roles**, and it tells you which ones it could not use. If none is signed in, the brief stops with a message that points to **Engine sign-in**. See [Install](01-install.md#engine-sign-in).

Then three engine stages run one after another. The [roles](02-concepts.md#roles) decide the engines:

1. **Drafting.** The Orchestrator's engine explores the component and writes a first draft.
2. **Revising.** Munazir's engine checks the draft against the code and writes a full revised version.
3. **Merging.** The Orchestrator's engine merges the two versions into the final text.

Mezkaa switches to the **Timeline** and opens its **Agents** tab. The Agents tab prints a line when each stage starts and finishes, and the engine's own output as it arrives. The strip at the top reads like `Generating brief · stage 2 of 3 (revising, Codex) · 1:12`, and the component's button reads `Generating… 2 of 3`.

![A brief generating: the stage shows on the component's button and in the strip](images/03-create-project-brief.png)

The brief is written only when all three stages finish. If a stage fails, the strip says `brief failed:` with the reason and the old brief, if there was one, stays as it was.

### When to regenerate

Click **Regenerate brief** after the component changes in a big way: a new framework, a moved folder, new build commands. The footer of the brief shows when it was made. A brief you edited by hand is replaced when you regenerate, so keep your own notes elsewhere.

## Your components at a glance

After the init step, the project's Settings list shows each component with `config ✓` and `brief ✓`.

![The project's component list in Settings](images/03-create-project-components.png)

Next: [Settings — General](04-settings-general.md).

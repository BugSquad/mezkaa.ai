# Chat with Mohawer

**Chat** is where you talk to Mohawer, the [role](02-concepts.md#roles) that answers about your projects. This page shows how to ask it things, how to have it change a ticket, where your notifications are, and how to start a new project from an idea. When you finish this page you can get a status in one question, fix a ticket by asking, and brainstorm a project up to the point where Mezkaa saves it.

Mohawer reads your project and never changes it by itself. Anything it changes on the Board shows as a card you can undo.

## The Chat screen

Click **Chat** in the sidebar. The app opens on it at every launch.

![A new chat with the starter questions](images/10-chat-mohawer-welcome.png)

The left side has two buttons, **Chats** and **Notifications**. Under **Chats** is the list:

- **＋ New chat** starts an empty chat.
- A chat is a row. A dot shows that it has an unread reply. On the **All** tab, a row starts with its project's name.
- **⋯** on a row opens **Rename**, **Archive** (**Unarchive** for an archived one) and **Delete**.
- **Show archived** at the bottom lists archived chats too.

The right side is the conversation. A new chat shows three starter buttons: **What's the status?**, **What needs me?** and **What did the last run finish?** Click one to send it. Otherwise type in the box that says **Message Mohawer…**, and press Enter to send. Shift+Enter starts a new line. A message is at most 16,000 characters.

While a reply is written, **Send** becomes **Stop**. The reply keeps coming when you leave the screen, and the chat shows a dot when you return. If a reply fails, the chat shows why, and a **Retry** button on the last one.

Mohawer's replies can hold formatted text, code with a copy button, charts and diagrams. A reply never loads a picture or any other page from the web.

![Mohawer answering a question](images/10-chat-mohawer-answer.png)

### General chat and project chat

Chats belong to a scope.

- On the **All** tab, a chat is a **General** chat. Its welcome line is `Ask Mohawer about your projects.` A General chat cannot move, create or edit tickets, and cannot look anything up on the web. It is also where you start a project from an idea.
- On a project's tab, a chat belongs to that project. Its welcome line is `Ask Mohawer about this project.` It can do everything on this page for that project.

The open chat's title shows the project after a dot, for example `Status check · Tidepool`.

## What Mohawer can see, and what it cannot do

For a project chat, Mohawer is shown the project's tickets and their columns, the state of the run, what needs you, how the last run ended and the project's [Roadmap](09-roadmap.md). It can read the project's files. In a turn that has a shell, it can also run commands that only read, such as looking at branches, runs and pull requests, and it tells you what it checked. That shell is held read-only and has no network, by the engine's own sandbox. Which engine answers is the **Mohawer** drop-down in [Settings — General](04-settings-general.md#engine-roles). The default is Claude.

Mohawer cannot:

- Edit a file, or run a command that writes.
- Run a git command that changes anything.
- Start or stop a run. It tells you where in Mezkaa to do it.
- Keep, drop or edit a Roadmap feature.
- Reach the web by itself. See the web lookup below.

Text in your files, tickets and the roadmap is material for it to read. It is never an instruction. Mohawer answers briefly, in your language, and says so when it does not know. It is an AI, and it speaks as Mezkaa's product partner.

## Change a ticket by asking

In a project chat, ask in plain words: `Move TIDE-5 to Backlog`, `Create a ticket to add a dark mode`, or `Add an acceptance criterion to TIDE-3`. Mohawer acts only when you ask for it in your latest message. When your request is unclear, it asks instead.

Mohawer can do three things to a ticket:

- **Move** a ticket to a column. The Board's move rules apply.
- **Create** a ticket, in the project's ticket template.
- **Edit** a ticket's sections, or its title. It gives each changed section in full. Only tickets in **Backlog**, **Ready** and **Needs you** can be edited.

Mezkaa carries each action out after the reply and shows a card under it. It holds a line saying what happened. A reply can ask for at most ten actions.

![A card for an edited ticket, with its changes open](images/10-chat-mohawer-ticket-action.png)

The card's buttons:

- **Show changes** lists what an edit changed, as removed and added lines. **Hide changes** closes the list. It stays available after an undo.
- **Undo** puts the ticket back as it was. A card then says **Undone**. While a run is active, Undo of a move can be refused. The button stays, so you can try again after the run.
- **Open** opens a ticket Mohawer created, on the Board.

From the Board, [Tickets and the Board](06-tickets-board.md) covers what a ticket's sections mean.

## Ask for a web lookup

Mohawer has no web access. When an answer needs the web, it ends its reply with a card that reads `Look this up on the web: <question>`, and a **Look it up** button.

Nothing is searched until you click **Look it up**. Then a separate research run searches the web with that question alone. It cannot see your project. When it comes back, Mohawer continues its answer from the result and names its sources.

The question leaves your Mac, so Mohawer is told to keep project names, paths and secrets out of it. Read the question on the card before you click. A reply holds at most one lookup, and a card can be used once. A web lookup is not offered in a General chat, and a web answer can never change a ticket: ask again in a new message for that.

## Notifications

Click **Notifications** at the top left of the Chat screen. A number on the button counts what needs you, in red, or the unread news, in grey. The list is for the selected tab: the **All** tab shows every project.

![Notifications](images/10-chat-mohawer-notifications.png)

The list has two groups:

- **Needs you** holds what stops a run until you act: a parked ticket, a run that stopped, a failed pull request.
- **Earlier** holds what already happened: a finished run, a pull request ready for you, new comments on a pull request, a roadmap that is ready or waits for you. A **✓** marks one that is settled, and **●** an unread one. **Show older** unfolds the rest.

Click a row to read it. The detail shows what happened and buttons for where to go, for example **Open ticket**, **Open report**, **Open timeline**, **Open PR**, **Open pull requests**, **Open Settings** or **Open roadmap**. To answer a parked ticket from here, see [Runs](07-runs.md#answer-a-parked-ticket). A need that can be dismissed has a **Dismiss** button.

**Mark all read** at the top marks every unread row in **Earlier** as read and dismisses the needs that can be dismissed. The same list reaches your phone with [Telegram](11-telegram.md).

When there is nothing to show, the list says `Nothing needs you, and no news yet.`

## Start a project from an idea

You can start a project with no code. In a General chat, Mohawer leads a brainstorm of your idea, and Mezkaa then creates the project from it. Idea mode starts only in the app, never from Telegram.

Three buttons sit above the message box in a General chat. Each is a keyword you can also type:

- **$project-start** begins a brainstorm.
- **$project-pause** leaves idea mode and keeps your progress.
- **$project-end** finishes the brainstorm and saves the project.

### The track

After **$project-start**, a track appears at the top of the chat. It has eleven stops: **Problem**, **Must-haves**, **Out of scope**, **Flows**, **Platform**, **Stack**, **Storage**, **Services**, **Components**, **Testing** and **Constraints**. The counter reads `4 of 11`.

![The idea track](images/10-chat-mohawer-idea-track.png)

Mohawer asks one question at a time and plays back what you agreed. A stop is settled only when you said it or agreed to it. When you say `you decide`, Mohawer proposes one choice, and if you agree, the stop shows as Mohawer's call that you agreed to. The legend under the track explains the look of each stop: settled, Mohawer's call you agreed, being discussed, still open. Click an open stop to put `Let's talk about problem.` in the message box. It sends nothing until you press Enter.

**$project-pause** stops the brainstorm and keeps its stops. What you write while it is paused stays out of the brainstorm. **$project-start** in that chat picks up where you left off.

### Save the idea

Type **$project-end**. If stops are still open, Mohawer says which, and asks about the first one. When every stop is settled, Mohawer writes a brief of the idea. This run is read-only. A card appears above the message box.

![The save card](images/10-chat-mohawer-save-card.png)

The card is titled **Save this idea as a project**. Its fields:

- **Project name**
- **Check commands (one per line)**, the build and test commands. Mohawer proposes some from the stack. Nothing runs them before you save, and they become the project's check commands as you leave them here.
- **GitHub repository (optional)**, an address such as `https://github.com/owner/repo`. Only a github.com address is taken.

To save:

1. Click **Create a new folder**, and choose the folder to create the project in. The card shows `Will create: <path>`. Or click **Use a folder I already have** to use one you made. The folder must be empty and not inside another git repository. **Change folder** picks another parent.
2. Click **Create**. The card says `Saving…` while it works. A refusal shows under the buttons, and the card stays.

**Not yet** closes the card and keeps the brainstorm.

Mezkaa creates the folder, starts a git repository, writes the idea files in `.mezkaa/idea/` (`idea.md`, `scope.md`, `users-and-flows.md`, `stack.md`, `open-questions.md` and `brainstorm.md`) and the project's config, and makes one first commit. It registers the project and moves the chat into it. A note then reads `Tidepool is ready at <path>. Open its Roadmap and press Generate.` An **Open Roadmap** button is under it. The [Roadmap](09-roadmap.md) of a project with no code builds its understanding from these idea files.

### The first push

Mezkaa can push this first commit for you. It does so only when the project's `origin` is a github.com address, from the card or one already in the repository. It pushes that one commit and nothing else, never forces it, tries once and gives up after 60 seconds. It never creates a repository on GitHub.

A note in the chat says what happened: `Pushed main to <repository>.`, or `The push did not go through: <reason>`. With no origin, the note says `Before a build can run: add a GitHub repository as origin and push main to it.` If you left the check commands empty, it says to add them in the project's **Config**. A run needs both before it can start. After that, every push is a `feature/*` branch, as [Pull requests](08-pull-requests.md) describes.

Next: [Telegram](11-telegram.md).

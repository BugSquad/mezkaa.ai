# Telegram

This page shows how to connect a Telegram bot to Mezkaa, so alerts reach your phone and you can answer a parked ticket from there. When you finish it, your phone gets a message when a run needs you, and you can ask Mohawer a question, answer a parked ticket and start a stopped run again without opening the app. The page has no pictures, because there is no demo bot to show.

Two things to know first.

- Messages pass through Telegram's servers. Mezkaa sends the text of its alerts there, and Mohawer's answers.
- Mezkaa must be running. The bot is part of the app: it reads your messages and sends alerts only while Mezkaa is open.

The bot is optional. Nothing else in Mezkaa depends on it. The Telegram section of Settings is also described in [Settings — General](04-settings-general.md#telegram).

## Create a bot and connect it

You make the bot yourself, in Telegram, with BotFather. BotFather is Telegram's own account for making bots.

1. In Telegram, open **@BotFather** and send `/newbot`. Follow its questions: it asks for a name and a user name for the bot.
2. BotFather replies with a token. Copy it.
3. In Mezkaa, click **Settings** in the sidebar, stay on **General**, and scroll to **Telegram**. The section reads `In Telegram, open @BotFather, send /newbot and follow its steps.` and `Paste the token it gives you:`.
4. Paste the token into the field labelled **Bot token**, then click **Connect**. A token looks like `123456789:` followed by at least 30 letters, digits, `_` or `-`. Mezkaa also accepts it with a leading `bot`. If it does not look like one, Mezkaa says `Telegram did not accept this token`. If Telegram cannot be reached, it says `Could not reach Telegram`.

Mezkaa keeps the token in your Keychain. It clears the field after you click **Connect**, and it never shows the token again. It does not store the token in the app's database or in a project.

## Pair your phone

Pairing ties the bot to your Telegram account. Until you pair, the bot answers nobody.

1. After **Connect**, the section shows `Bot: @<your bot's name>`, a link, and the line `Open this link on your phone, or press the button, then press Start:`.
2. Open the link on your phone. Or click **Open Telegram** on this Mac, or **Copy link** and send the link to your phone.
3. In Telegram, press **Start**. The link carries a one-time code, so Telegram sends it for you.
4. The Settings section changes to `Paired with <your name> (@<your user name>) through @<bot>`, and the bot sends `Paired with Mezkaa. Send status, or ask a question.`

While you wait, the section says `Waiting for Start… the link works for 10 more minutes.` The link works for 10 minutes. After that the section says `The link has expired.` Click **New link** for a fresh one. **New link** is also on the waiting screen, if you want to start over.

Only one account can be paired. To pair another, click **Disconnect** first. **Disconnect** removes the token from the Keychain and forgets the pairing. You connect again with a token from BotFather.

## Turn alerts on or off

Once paired, the section shows:

- **Send alerts to Telegram**, a check box. It is on after you pair. Clear it and Mezkaa stops sending alerts. You can still ask questions from the phone.
- **Send a test message**. It sends `Test message from Mezkaa.` A short note next to the buttons says `Sent`, or why it failed.
- **Disconnect**.

When Telegram has a problem, a red line shows under the section. These are the lines, and what to do about each:

| Line | What to do |
| --- | --- |
| `Could not reach Telegram. Trying again.` | Nothing. Mezkaa tries again by itself. Check your network if it stays. |
| `Another program is using this bot.` | Something else reads this bot's messages with the same token. Stop it, or make a new bot. |
| `Telegram no longer accepts the token. Connect again.` | The token was revoked or replaced in BotFather. Click **Disconnect**, then connect with the new token. |
| `You blocked the bot in Telegram. Unblock it, then send a test message.` | Unblock the bot in Telegram, then click **Send a test message**. |
| `An alert's text became a link on the phone. Please report this.` | Report it. Telegram made a link out of text in an alert that should have no link. |
| `Could not read the bot token from the Keychain. Restart Mezkaa, or connect again.` | Restart Mezkaa. If it stays, **Disconnect** and connect again. |
| `Paired, but the pairing could not be saved. It will be lost when Mezkaa closes.` | The pairing works for now. After you quit, pair again. |

## What an alert says

An alert is one message about one thing that happened in a project. It starts with a mark that tells you how urgent it is, then the project's name and what happened.

| Mark | What it is about |
| --- | --- |
| 🔴 | A parked ticket, a stopped run, a failed pull request, or a roadmap that stopped. |
| 🟠 | Every engine needs a sign-in, the machine cannot run its checks, or the base is already red. |
| 🟢 | A pull request is ready for you. |
| 💬 | New comments on a pull request. |
| ⚪ | A run finished. |
| 🗺 | The Roadmap needs you: its understanding to check, features ready, or tickets written. |

The same things are under **Needs you** and **Earlier** in Chat > **Notifications**, see [Chat with Mohawer](10-chat-mohawer.md#notifications). The alert and the notification carry the same facts.

The first line is the project and the ticket or title. For a parked ticket it reads `Tidepool · TIDE-13 parked`, and the ticket's title follows on its own line. Then come the reason, what Mezkaa tried (after `Tried:`), and what to do (after `To do:`). When Mezkaa was late sending an alert, more than two minutes after the event, the reason starts with the time of the event. A pull request alert ends with the pull request's link. That is the only link in an alert. Everything else is plain text, so Telegram does not turn a file name or a user name in a reason into a link.

A parked ticket's alert can carry buttons, which are the answers the ticket offers:

- **Try again**
- **Use Codex** (or the name of another engine): put the ticket back with that engine, for this ticket only. There is one button for each engine on offer.
- **Allow once**: shown only when the ticket stopped because it could not write to a path. The alert names the path on a line that reads `Allow once: <path>`.

Under the buttons the alert reads `Reply to this message to try again with a note.` A ticket that waits for another one says `Answer <ticket> first.` and has no buttons. The alert of a stopped run has one button, **Start again**.

When a button has done its job, or you answered the same notice in the app, Mezkaa takes the buttons off the alert. The rules are the same as in the app. See [Runs](07-runs.md#answer-a-parked-ticket).

## What your phone can do

There are three things.

### Ask Mohawer

Send the bot a text message. Mohawer, the chat engine, answers it in your project's chat. Read [Chat with Mohawer](10-chat-mohawer.md) for what Mohawer can see. The answers come back as messages. A long answer is cut after four messages, and the last one ends with `… the rest is in Mezkaa's chat.` A chart reads `(a chart: open this chat in Mezkaa)`. While Mohawer works, Telegram shows that the bot is typing. If you send a second question while one is being answered, the bot says `Still answering your last question.`

The questions go into a chat called **Telegram** in the project, so you can read them in the app. With more than one project, each answer starts with the project's name.

A few short words are not questions:

| Send | What you get |
| --- | --- |
| `status` | Where every project stands: its run, how many need you, and how many tickets are done. |
| `projects` | The list of projects. An arrow marks the one your questions are about. |
| `project <name>` | Switches the project your questions are about. A part of the name is enough. |
| `new` | Starts a fresh chat on the current project. |
| `help` | Lists `status`, `project <name>` and `Anything else: a question for Mohawer`. |

A slash before the word works too, for example `/status`. Mezkaa picks the project by itself: the one you chose, else the one with a run, else the one you last had open, else the first in the list.

### Answer a parked ticket

Tap a button on the parked ticket's alert. The bot replies to the alert with what happened, for example `TIDE-13 is going back into the run.` or `Started a run for TIDE-13.` A line can say `TIDE-13 will go in when the current run has ended.` When Mezkaa could not start the run, the line reads `TIDE-13 is Ready, but the run did not start: <reason>.` and has a **Try again** button. That one tries the start again. It does not give the phone a new power.

To answer with a note for the worker, reply to the alert message with your text. The bot repeats the text and asks `Try TIDE-13 again with this note?` with two buttons:

- **Try again with this note** puts the ticket back, and the worker reads the note first.
- **Ask Mohawer instead** sends your text to Mohawer as a question about that ticket.

An offer does not last forever. A late tap gets `That offer has expired. Reply to the alert again.` An answer counts once. A second tap on the same ticket gets a line that says it has moved on, and nothing is done.

### Start a stopped run again

A stopped run's alert has **Start again**. It does what the same button does in the app, see [Runs](07-runs.md#start-again). The bot answers `Started the run.`, `The run did not start: <reason>.` or `A run has started since. Nothing was done.`

## What your phone can never do

The phone is for telling you things and for three small actions. It cannot:

- Start a run from nothing. **Start again** only restarts a stopped run, and an answer only puts a ticket back.
- Create, move or edit a ticket. When Mohawer's answer to your question would change a ticket, Mezkaa refuses the change. It happens only in the app.
- Look something up on the web, or start, pause or end an idea. Idea mode starts only in the app.
- Merge, close or approve a pull request. Mezkaa never does, from the phone or from the app.
- Change a setting or a role, add a project, or disconnect the bot. Those live in the app.

The bot answers one person. A message is read only when it comes from your own account, in your private chat with the bot. Messages from anyone else, and from a group, are ignored. Before pairing, the bot reads only the exact `/start` code of the link. A message that is more than two minutes old when Mezkaa reads it is not acted on. The bot says `Mezkaa was not running when you sent that. Send it again.`

Next: [Troubleshooting](12-troubleshooting.md).

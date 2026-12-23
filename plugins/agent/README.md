# Agent

English · [简体中文](README.zh-CN.md)

A chat in a panel beside the editor for coding agents that speak the
[Agent Client Protocol](https://agentclientprotocol.com): Claude Code, Codex, Gemini CLI and the
other agents of the Agent Client Protocol registry, or a command of your own. The agent reads and searches your project, runs its tools and
commands, and changes files. Review the changes under the chat and choose which to keep or reject.

Hover over the status dot right of the agent button to check the connection or over the agent
button to see the chat title.
The agent button shows the icon and name of the agent with a down arrow. Choose it to open the
picker. It has the heading **Choose an agent** with a close button at the right end, a search box
and one row for each agent. The search box has the focus, so type a name to search. **Up** and
**Down** move the highlighted row and wrap around at the ends, **Enter** switches to the
highlighted agent and **Escape** returns to the chat. Choosing a row switches to that agent too.
Each row has the icon and the name of the agent, a muted line under the name and a check at the
right end for the current agent. The muted line says **Current** for the current agent,
**Downloads on first use** when the program of the agent is not in the cache of the plugin yet,
and **Needs Node.js** when the agent is an npm package that is not installed and `npm` is not on
the `PATH`. Rows that need no remark keep a blank line, so all rows have the same height. For a
folder on an SSH host only **Current** shows, because the agents are cached on the host.
**Custom** stays below a separator with a line that says what it does. The search matches the
names, and **No matching agents** shows when none does. Switching ends the previous agent’s
process. Choose the close button, press **Escape** in the search box or choose the agent button
again to return to the chat without switching.

The **New chat** and **History** buttons stay in place in every state. They are dimmed while they
do not apply, and **History** says why while the agent replies. When a reply is running or messages
are queued, **New chat**, switching the agent and opening a chat from the history first ask in
the chat whether to stop and start over, with **Stop and start a new chat**, **Stop and switch to**
the agent or **Stop and open this chat**, and **Cancel**. Otherwise they act at once.

The agent starts when the panel opens and again when you pick another agent. The icon of the
agent, large and faded, in the colour of its brand, stays behind the chat in every state: empty,
with messages, while the agent works, when it asks you to sign in and when it fails. Agents
without a known brand colour get a neutral grey. The picker, the history and the setup view of
the custom agent do not show it. While the chat is empty, the panel shows only the sentence
**Ask a question or describe a change.** It makes room while something shows above the input, such
as the list of commands, a confirmation or the changed files. Type a message and press **Enter** or choose
**Send**. **Shift+Enter** starts a new line. **Stop** ends a reply and **New chat** opens a new
session. Open or close the panel with the
button at the right end of the status bar. The panel sits on the right of the editor, and you can
drag its edge to resize it.

While the agent is not running, the chat says **Send a message to reconnect** with a
**Reconnect** button. If the agent program ends or cannot start, the chat says **Couldn’t connect
to** the agent with a short reason and a **Reconnect** button. The whole text is under **Show
details**, and the status dot tells the reason on hover. Sending the next message starts the agent
again before it is sent. If the agent starts again while the chat shows an earlier conversation,
the chat adds a notice that the agent starts a new chat and cannot see the messages above.

## Messages and commands

While the agent has not sent anything yet, between its tool calls and whenever it goes quiet during
a reply, the chat ends with a **Thinking** line with moving dots. It disappears as soon as text or
a tool call arrives. Thoughts of the agent keep their own collapsible entry. While a thought is the
last entry and still streaming, its title is **Thinking** with moving dots in place of the line,
and afterwards it reads **Thought**. The working line sits above any queued messages, so the
queue stays last.

The input stays enabled while the agent works, and its placeholder reads **Queue a follow-up…**.
A message sent with **Enter** during a reply joins the queue and appears in the chat as **Queued,
sends after this reply**, with a **Stop and send** link and a **Remove** link. **Stop and send**
stops the current reply, waits for it to end and sends that message. When a reply ends normally,
the queued messages are sent one at a time in order. **Stop** ends the reply with the notice
**Reply stopped.** and sends nothing, and the messages that are left show that they are paused,
each with a **Send now** link. Queued messages are dropped when you start a new chat or switch
agents.

Tool calls that have details show a right or down arrow before their icon. Choose the title or
an icon to open or close the details. They show the full path of each changed file with its
**Diff** button, the full command and the end of its output, which says **Last 4 lines** when the
output is longer, and how many more diffs are not shown when there are more than five.

When the agent offers commands, the placeholder of the input mentions `/`. Typing `/` at the start
of the input lists the matching commands above the input, those that start with the typed text
first. The list is a card of limited height that scrolls. Each command is one row that you can
choose anywhere, with its name and below it its whole description in muted text. The first match
is highlighted when the list opens and whenever the typed text changes. While the list shows,
**Up** and **Down** move the highlight and wrap around at the ends, and the highlighted row stays
in view. **Tab** or **Enter** replaces the input with `/` and the highlighted command followed by
a space, as choosing the row does, and **Enter** does not send. **Escape** closes the list until
you change the input. While the list is hidden, **Enter** sends the message. When more commands
match than are listed, the list ends with **Type more to narrow the results**.

## Images

Images that the agent sends, in a message or on a tool call, appear in the chat in the order they
arrive, between the text around them, and also when a past chat is loaded. Tool call images sit
below the tool row. PNG, JPEG, GIF, WebP and SVG images are drawn at their own size, scaled down to
the width of the panel. Other types and images over 3 MB (2 MB for SVG) are replaced by a muted
line such as **Image not shown: too large**. Winc keeps the images under a name and the page
refers to that name. A chat holds up to 32 MB of images, and when a new image does not fit the
oldest ones are dropped and show **Image not shown: image limit reached**. Images are also freed
when a new chat starts, when you switch agents, and when no message or tool call shows them any
more.

When the agent says it accepts images, an attach button appears left of the dropdowns beside
**Send**. There are four ways to attach an image. Paste an image from the clipboard into the
input. Drag image files from the file manager or the file tree onto the input. Choose the attach
button to open the file chooser for PNG, JPEG, GIF and WebP files, where several files can be
chosen. Or right-click an image file in the file tree, or its tab, and choose **Attach to Agent
chat**. PNG, JPEG, GIF and WebP files up to 3 MB are accepted, up to 5 for one message. A file
that is not an image of these types or is larger than 3 MB gets a short notice, and the other
files are still attached. A thumbnail with a remove button shows above the input. **Send** sends
the text and the images together, and an image alone is enough. Images in a queued message show on
the queued card. The images you send show inside your message in the chat, below its text.
Agents that do not accept images get no attach button, and the menu entry says so in a notice.

## Chat history

The history button in the top bar, available while the agent is ready and idle, replaces the chat
with the heading **Chat history**, a **Back to chat** button and the past chats of the current
agent and folder, newest first. They are grouped under **Today**, **Yesterday** and **Earlier**
by the local calendar day. Each shows its title in full, wrapped when it is long, with how long ago
it was in muted text, and the open chat is marked **Current chat**. Without chats the view says
that there are no chats yet for this agent in this folder. The list comes from the agent when it
can list its sessions. Otherwise it holds the chats
this plugin started, up to 50 for each agent, which are kept with their id, title, time, agent and
folder in the `.winc-agents` folder. A title is the one of the agent or the first message.

Choose a chat to load it. An agent that can load sessions replays the messages into the chat, and
a muted separator **Resumed:** with the title closes the replay. The block of context that the
plugin adds to each message is left out of the replayed text. An
agent that can only resume sessions continues the chat without showing the earlier messages and
says so. If the agent can do neither, the view shows the first message with a note that this agent
cannot resume chats and a **Back to history** button. If the agent cannot open the chat, the chat
starts empty with the notice **Couldn’t reopen this chat. Started a new chat instead.** Replayed
file changes are shown on their tool calls but are not added to the list of changes under the
chat. **New chat** always opens a fresh session.

## SSH workspaces

When the workspace is a folder on an SSH host, the agent runs on that host in that folder, so it
sees the project files and the tools there. The plugin starts the local `ssh` program for the host
as Winc shows it, which is an entry of `~/.ssh/config` or `user@host`, with an optional `:port`.
It never asks for a password or a host key and reuses the connection that Winc keeps open for the
folder when your settings leave connection sharing unset. The panel shows **Connecting to** the
host while it starts. Hosts must run Linux or macOS. For a Windows host the panel says that agents
cannot run there.

Agents are installed on the host, in `~/.cache/winc-agent/agents`, once for each version. A program
from the registry is downloaded there with `curl`, checked with `sha256sum` or `shasum` and
unpacked with `unzip` or `tar`, using the build for the system that `uname` reports. An npm
package is installed there with `npm` and starts without network access. A custom command runs on
the host as well. API key files are read on this machine, and the key reaches the agent through the
standard input of the connection, not through a command line. Programs on the host are found with
the `PATH` of its login shell.

File reads of the agent use the files on the host, so the unsaved text of open documents is
included. Winc applies writes through the editor to folders on this machine only, so a request of
the agent to write a file on the host fails with an error and changes nothing. Agents that edit
the files themselves on the host work as usual. Winc lists the changes of local files only, so
for a host the plugin keeps its own list from the diffs that the agent reports on its tool calls.
**Diff** compares the reported texts with the file on the host. **Keep** removes a row. **Reject**
removes a file that the agent created with `rm` on the host when it has not changed since. It
cannot write the earlier text of an edited file back, so for those files **Reject** shows an error
and leaves the file and the row in place. Commands of the agent run in terminal tabs that start
`ssh` and run the command in the folder on the host. If the connection to the host is lost or
stalls, the agent ends and the chat shows the error with a **Reconnect** button.

## Agents and sign in

The agent does the signing in. After it starts, it may list sign in methods. The chat then shows
the heading **Sign in to** the agent, one line and the methods as buttons, and the placeholder of
the input and the status dot say that signing in starts the chat.

- An agent method, such as signing in with a ChatGPT or Google account, is started by the agent,
  usually in your browser. Wait for it to finish.
- A terminal method shows the exact command. Choose **Run in terminal** to run it in a Winc
  terminal. When the command ends, the plugin starts the agent again. While it runs, the chat
  says to complete the sign in in the terminal. If the terminal cannot be opened, the error
  appears in the chat.

The list holds every agent of the registry that is published as a program or as an npm package,
except entries marked legacy. Popular agents appear first, followed by the rest in alphabetical
order. **Custom** stays below the list even when you search or scroll.
Agents that need `uvx`, such as fast-agent and
minion-code, are not listed. The plugin keeps the last registry in its own folder, so the list
appears at once and works offline, and it loads the registry and the icons again in the
background. Without a registry and without a network, the list holds Claude Code, Codex, Gemini
CLI and Custom.

| Agent | How it starts | Subscription | API billing |
| ----- | ------------- | ------------ | ----------- |
| Claude Code | The program from the registry. Where none exists for your system, such as Windows, the npm package | The Claude sign in method | The Anthropic Console method, or an Anthropic API key file |
| Codex | The npm package | The ChatGPT method | An OpenAI API key file and the API key method |
| Gemini CLI | The npm package | The Google sign in method | A Gemini API key file and the API key method |
| Other agents of the registry | The program or the npm package of the registry | The sign in methods of the agent | Up to the agent |
| Custom | The command saved in the panel | Up to the agent | Up to the agent |

### Custom agent

Choose **Custom** to run a command of your own. It must speak the Agent Client Protocol on standard
input and output. While no command is saved, the picker offers **Set up custom agent…** and the
panel shows a setup view with a **Command** box, an **Arguments** box and the hint that takes one
argument per line and that the command must speak ACP. **Save and connect**, which starts the
agent, stays dimmed while the command is empty. The composer stays disabled until a command is
saved. The command and arguments are kept in the `.winc-agents` folder inside the plugin folder.
Once a command is saved, the chat shows it as a muted line, and a chat that is not running shows
an edit button next to it that brings the setup view back. The Custom entry of the picker has an
**Edit command** button for a saved command, also while the agent runs. Saving a new command then
reconnects the agent and ends the current chat, as the note says, and **Cancel** leaves the
setup view.

### API keys

The plugin never stores a key. In the settings, choose a file that holds only the key. The plugin
reads the file each time it starts the agent and hands the key over in an environment variable of
the agent process: `ANTHROPIC_API_KEY` for Claude Code, `CODEX_API_KEY` for Codex and
`GEMINI_API_KEY` for Gemini CLI. Without a key file for Claude Code, `ANTHROPIC_API_KEY` is set to
empty, so a key from the environment is not used by accident. Plugin settings marked secret are not
available to code plugins, which is why the key is read from a file.

## Installing agents

The plugin loads the list of agents from `cdn.agentclientprotocol.com` in the background, at most
once a day, and downloads the icon of each agent into the `icons` folder inside `.winc-agents`.
The first time an agent that is a program starts, the plugin downloads the program with `curl`, checks
its SHA-256 against the list with `shasum`, `sha256sum` or `certutil`, and unpacks it with `tar`.
The program is kept in the `.winc-agents` folder inside the plugin folder, together with the list
and the choices the plugin remembers. Agents published as an npm package are installed once with `npm install` into their own folder
inside `.winc-agents`, and the panel says so while it downloads. They start from that folder
without `npx` and without network access, and a newer version replaces the older one. A plugin
update replaces the plugin folder, so the next start may download the agent again.

## Model and mode

Compact dropdowns beside **Send** set the model, thinking level and mode the agent offers, in that
order. They form one group on the left of the line with **Send**, or **Stop** during a reply, at
the right. Each shows only its current value, with the names of the agent in full, and hovering
over it shows its name and value, such as Mode: Manual. The menus open upwards. A dropdown is
left out when the agent offers no choice for it. In a narrow panel the line may wrap. When the
agent refuses a change, the chat says which setting failed. The
plugin remembers your choices for each agent and applies them in the next session and again when
you load a past chat.

## Permissions and file changes

When the agent asks for permission, a card asks **Allow** the agent to do what the tool call
says, such as edit a file. For an edit it lists each file with its added and removed lines and a
**Preview changes** button that opens the texts of the tool call, never the file on disk.
**Allow once** is the main button, **Deny** sits next to it, and the option that allows for the
whole session is a link below with the wording of the agent. An option of a kind this plugin does
not know keeps the label of the agent and a neutral look. While a request waits, the status dot
says that the agent waits for your approval.

When an agent writes through Winc in a folder on this machine, the editor saves the change as one
undo step and creates any missing files and folders. Some agents write files themselves and report a diff on a tool call.
Both appear in the same list under the chat. A single changed file is one row with its name, its added and
removed lines and the **Diff**, **Keep** and **Reject** buttons. Several files show **N files
changed**. Choose it to show one row per file. A row uses as much of the path as it takes to tell
files with the same name apart. The changes belong to the files in the folder, so the list stays
when you start a new chat, open a past chat or switch agents, and it is cleared when the folder
changes. A tool diff counts when the tool call finishes, so a file waiting for
permission or a denied edit is not listed. The plugin treats the texts of a tool diff as parts of
the file, not as the whole file.

Shell edits such as `sed -i` stay untracked when the agent reports no diff.

- **Diff** opens the text from before the agent first changed the file and the text now, side by
  side in a tab. For a file the agent created, the left side is empty. For a change tracked only
  through tool diffs, the earlier text is rebuilt by undoing the reported edits in the current
  text. If they no longer fit, the tab shows the reported texts instead.
- **Keep** accepts the file and removes it from the list.
- **Reject** puts the file back as it was before the agent changed it. A file the agent created is
  moved to the trash or deleted if no trash command is available. For a change tracked only
  through tool diffs, the plugin rebuilds the earlier text by undoing the reported edits in the
  current text. If an edit no longer fits the text, or a created file differs in the saved or
  unsaved text, the plugin leaves the file in place and warns you.
- **Keep all** and **Reject all** sit below the rows of several files and do the same for every
  file in the list. **Reject all** first asks, in the list, whether to reject the changes to that
  many files. Rejecting never restores a file over later edits: when the text of a file that
  Winc tracks no longer matches what the agent last wrote through the plugin, the file is left in
  place with a notice.

File requests through the plugin are limited to the workspace and include unsaved text in open
documents. Each message also tells the agent the active file and the selection range, but not
the contents.

## Terminals

Commands sent through the plugin run in Winc terminals. Each opens a tab in the terminal panel,
behind the tab you are in, and the tool call in the chat shows the command and the end of its
output. The agent can read the output, wait for the command, stop it and release the terminal.
Terminals that the agent no longer needs are released when the chat ends. A command that is still
running then stops, and its tab stays open.

The command line of the agent runs in `sh -c`, or in PowerShell on Windows, in the workspace folder
or in a folder inside it. Winc does not allow a command to set `PATH` or `HOME`, so the plugin leaves
these two out of the variables the agent asks for. The terminal module of Winc has to be turned on.
If a terminal cannot be opened, the error appears in the chat and the agent gets an error too.

For a folder on an SSH host, Winc can only open a terminal on this machine. The terminal then runs
`ssh` with the command, so the command runs in the folder on the host and the tab shows its output.

## Settings

| Setting | Meaning |
| ------- | ------- |
| Anthropic API key file | A file with an Anthropic API key for Claude Code. |
| OpenAI API key file | A file with an OpenAI API key for Codex. |
| Gemini API key file | A file with a Gemini API key for Gemini CLI. |

## Requirements

- `curl` and `tar` on the `PATH`, and `shasum`, `sha256sum` or `certutil` to check downloads.
  macOS, Windows 10 and later, and most Linux systems include them.
- Node.js with `npm` for Codex, Gemini CLI and Claude Code on systems without a download of it.
  Install it from [nodejs.org](https://nodejs.org/en/download).
- A workspace folder, on this machine or on an SSH host. A host needs Linux or macOS, `sh`, `curl`
  and `tar` or `unzip` to download agents and `npm` for agents published as npm packages. This
  machine needs `ssh` for hosts.
- The terminal module of Winc, for the commands of the agent and for the sign in commands.
- A Winc that reports capabilities revision 35 for the clickable rows, 36 for the keys of the
  command list and the picker, and 37 for pasting and dropping images and the file chooser. An
  older Winc keeps links in the command list, buttons in the picker, no keys, a dialog for the
  path of an image in place of the file chooser, and no paste or drop.

The plugin starts the agent programs and `npm` itself, so it asks for the permission to start
programs. It also asks for the permission to change files in the workspace. The agents run commands
and change files on your behalf under your account, so connect only agents you trust. What you type, and the files the agent reads, go to the service of the
agent.

The plugin runs as the native program `.winc-bin/winc-agent` (`.exe` on Windows) in the plugin
folder. To build it, run `cargo build --release` and copy `winc-agent` from `target/release` into
`.winc-bin`.

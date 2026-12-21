# AccessTerm for Windows

AccessTerm is a terminal built for screen reader users: NVDA, JAWS and Narrator. It is the
Windows version of the Mac app of the same name, rebuilt on Windows' own pseudo console
(ConPTY), its own text controls and its own screen reader interfaces.

A normal terminal is one big grid of text that a screen reader has to review, and everything --
what you typed and what the computer printed -- lives in that one grid. AccessTerm splits it
up: output is a plain, read-only text area you arrow through, and there is a separate, real
edit field at the bottom for typing. Both are standard Windows controls, so your screen reader
reads them the way it reads any text.

It needs Windows 10 version 1809 or later; Windows 11 is recommended (command blocks and Tab
completion rely on escape sequences that Windows 11's console host passes through).

## On the Mac

This manual is written for Windows. AccessTerm also runs on the Mac, from the same code, with
VoiceOver; everything in it holds there too, with these differences.

**Keys.** Command does what Ctrl does in AccessTerm's own shortcuts, and Option what Alt does:
Ctrl+Shift+O is Command+Shift+O, Alt+Up is Option+Up. These are other keys altogether:

| Mac | Windows | Action |
| --- | --- | --- |
| Command+N | Ctrl+Shift+N | New window |
| Command+T | Ctrl+Shift+T | New tab |
| Command+W | Ctrl+Shift+W | Close tab |
| Command+Shift+W | | Close window |
| Control+Tab, Control+Shift+Tab | Ctrl+Tab, Ctrl+Shift+Tab | Next and previous tab |
| Command+F | Ctrl+Shift+F | Find; then Command+G and Command+Shift+G |
| Command+K | | Clear the transcript |
| Control+1 to Control+0 | Alt+1 to Alt+0 | Speak the last line, the 2nd from the end, ... |
| Command+period | Ctrl+Shift+X | Interrupt |

The Control key belongs to the shell and to programs. Control+C on the command line always
interrupts: copying is Command+C. While there is text on the command line, Control+A, B, D, E,
F, H, K, T and Y edit it, as in any Mac text field. Option types characters (@ and # on some
keyboards) and is never Meta. Shift+Enter and Control+Enter are sent as Escape, Enter, which is
"a new line" to Claude Code.

**Shell.** The default is your account's own. zsh gets what PowerShell gets on Windows -- command
blocks, exit codes, the folder for new tabs, Tab completion on the command line, history -- with
nothing to edit: AccessTerm has zsh read a file of its own first, which hands over to yours. It
turns off zsh-autosuggestions and the prompt on the right in its own terminals, because both
would be read as part of the line. Other shells (bash, fish) run, without those.

**Settings** are in ~/Library/Application Support/AccessTerm Rust. Another app called AccessTerm
has the plain name; the two do not touch each other's.

**VoiceOver** speaks what AccessTerm announces; there is nothing to install or to set up.

**Building** needs Rust, Xcode's command line tools and CMake. `./deploy-mac.sh` builds a release
and makes target/AccessTerm Rust.app, which you can move where you like (`--to <folder>` puts it
there). It is signed for the Mac it was built on only.

## What the window looks like

Two areas, top to bottom. Ctrl+1 and Ctrl+2 move between them from anywhere, and Tab moves
from the transcript to the command line.

1. **Transcript** (a read-only multi-line text field). Everything that has been printed, one
   line per logical line. Long lines that wrapped on screen are joined back into a single line,
   and the text does not wrap in the field either, so Up and Down always move one whole line.
   Read it with the arrow keys as you would any document -- no review cursor, no interaction
   mode. When a program repaints a line it already printed, that line is rewritten where it is
   instead of appearing twice. Either way, your caret stays on the text it was on. The last
   line is always the one the cursor is on -- the shell prompt, a half-printed line, a
   progress indicator, or a program's question -- and it is rewritten as it changes: when you
   run a command, the prompt line becomes the prompt with your command after it.
2. **Command line** (an ordinary edit field). Type here and press Enter to send. Everything a
   Windows edit field does works: the caret, Ctrl+arrows by word, Shift to select, Ctrl+Z,
   Ctrl+Backspace, accented characters and input methods. Your screen reader reads it with its
   own typing echo and caret settings.

Typing a character while the transcript has focus puts it on the command line and moves you
there, so you can start typing a command from anywhere.

## Starting in a folder, from anywhere

AccessTerm takes a folder (or a file, meaning its folder) and a command on its command line, so
it can be started from a shortcut, the Run dialog, another terminal, Explorer's "Open with",
or by dropping a folder or file on accessterm.exe:

```
accessterm [folder or file] [options]
  -d, --dir <folder>     start in this folder (a file means its folder)
  -c, --command <text>   run this command once the shell is ready
  -s, --shell <shell>    pwsh, powershell, cmd, wsl, or a command line, for this launch
  -- <command words>     everything after -- is the command
  -h, --help             the help
  -v, --version          the version
```

For example `accessterm .`, `accessterm C:\Projects\site -c "npm run dev"`,
`accessterm --shell cmd --dir %USERPROFILE%\Downloads` or `accessterm C:\Repos\app -- git
status`. A relative folder is taken from where AccessTerm was started, and `%NAME%` is expanded,
as a shortcut or the Run dialog would pass it. The command is sent as if you had typed it, once
PowerShell has drawn its first prompt (other shells get a moment to start), so it is in the
transcript and the history like any other. Only the first terminal is started this way; tabs and
windows opened afterwards start in your home folder with your usual shell. A folder that does not
exist, or an option AccessTerm does not know, is reported (in the console it was started from,
or in a message box) and nothing opens.

Only one AccessTerm runs at a time. Starting it again, with a folder or without, opens a new tab
in the one already running -- in that folder, with that command and shell -- and brings its
window to the front; the second copy exits at once. (A portable copy in another folder, with
settings of its own, is a separate AccessTerm.) This is also why remote access has one server.

## Windows and tabs

File > New Window (Ctrl+Shift+N) opens another terminal window; File > New Tab (Ctrl+Shift+T)
opens another terminal in this window, as a tab. Both start in the folder the tab you opened
them from is in; Settings > General > New tabs and windows start in can make that your home
folder, or a folder you choose, instead. (PowerShell and the Command Prompt say which folder
they are in; a shell that does not, such as WSL, gives the folder it started in.)
Ctrl+Tab and Ctrl+Shift+Tab switch tabs.
Ctrl+Shift+W closes the tab, and Alt+F4 the window -- each asks first if a program is running
in it; a shell sitting at its prompt closes without a word.

Each terminal is separate: its own shell, transcript and command blocks. Only the tab in front,
in the window in front, speaks. A build running in a background tab writes to its transcript in
silence; switch to it and read to catch up. The one thing a background terminal says out loud
is its bell, and it names the tab it rang in: "Attention in claude".

## Keyboard shortcuts

These are the defaults. Every one can be changed, or removed, in File > Settings > Key
Bindings (see "Settings" below). Apart from Ctrl+V, they use Ctrl+Shift, Ctrl+digit or Alt:
chords a terminal program hardly ever needs, so Ctrl+letter still means what it means to the
shell and to programs.

| Key | Action |
| --- | --- |
| Ctrl+Shift+N | New window |
| Ctrl+Shift+T | New tab |
| Ctrl+Shift+W | Close tab |
| Ctrl+Tab, Ctrl+Shift+Tab | Next and previous tab |
| Ctrl+1 | Focus the transcript, caret on the last line |
| Ctrl+2 | Focus the command line (or program input) |
| Ctrl+Shift+E | Go to the end of the transcript |
| Alt+Up, Alt+Down | Previous and next command |
| Alt+Shift+Up, Alt+Shift+Down | Previous and next message in a Claude Code session |
| Ctrl+Shift+O | Copy the output of the command the caret is in |
| Ctrl+Shift+C | Copy the entire transcript |
| Ctrl+V | Paste |
| Ctrl+Shift+F | Find in the transcript; then F3 and Shift+F3 in the transcript |
| Ctrl+Shift+S | Toggle speaking of new output |
| Ctrl+Shift+J, K, H | Read the line, word or character at the cursor |
| Ctrl+Shift+R | Repeat the last announcement |
| Ctrl+Shift+V | Review all the output as a web page, with commands and keyword lines as headings |
| Alt+1 to Alt+0 | Speak the last line, the 2nd from the end, ... the 10th (blank lines and lines of only symbols skipped) |
| Ctrl+, | Settings |
| Ctrl+Shift+X | Interrupt: send Control-C from anywhere |

### In the transcript

- Arrows, Ctrl+arrows, Home, End, Ctrl+Home, Ctrl+End, Page Up and Page Down move the caret;
  your screen reader reads what you move over. Shift extends the selection; Ctrl+A selects all
  and Ctrl+C copies.
- Ctrl+1 goes to the transcript with the caret on the last line, and says nothing of its
  own: your screen reader reads the line you land on.
- Alt+Up and Alt+Down step between commands. Each stop lands on the command itself and speaks
  it, plus its exit code if it failed: "git pul, exit code 1". From the middle of a
  command's output, Alt+Up goes to the top of that command first.
- Inside a command that holds a conversation of its own -- a Claude Code session -- the same
  keys step between its turns, speaking each question. See "Turns inside a command" below.
- New output only scrolls the view when the caret is already on the last line, so moving back
  to re-read something holds your place, and Ctrl+Shift+E puts you back to following along.

### In the command line

- **Enter** sends the line. The text and the Enter are sent as two separate writes: programs
  tell typing from pasting by how much arrives at once, and Claude Code treats anything over
  about sixty characters as a paste. While a program is running, the Enter follows the text
  after 150 milliseconds rather than at once: some programs (Codex, for one) take characters
  that arrive together as a paste and an Enter close behind them as a new line inside it,
  not as "send". What the program shows in that moment -- your text in its input box, the
  suggestions it offers for it -- is not spoken.
- **Up and Down** bring back earlier commands onto the command line, where they are read out
  and can be edited before Enter. History comes from PowerShell's own history file plus what
  you run here; past the newest entry you get back what you were typing. While a program is
  running (a REPL, Claude Code), Up and Down go to that program instead.
- **Tab** completes. What you have typed goes to PowerShell, it completes at your caret, and
  the completed line comes back onto the command line. What is spoken is the word the
  completion produced; when there are several possibilities they are listed: "Get-Ch, 12
  possibilities: Get-ChildItem, Get-Character, ...". Anywhere else (a program, bash over
  ssh) Tab goes to whatever is running, after anything you typed.
- **Left, Right, Home, End, Delete and Backspace** move through and edit the command line
  while it has text, so you can review what you typed. On an empty command line, when the
  program running reads single keys, they go to that program: a setting that Left and Right
  change (Claude Code's effort level), or the line a remote shell holds after Tab.
- **Ctrl+C** copies when text is selected, and otherwise sends Control-C (interrupt). **Ctrl+Z**
  on an empty line sends Control-Z (end of input on Windows), and otherwise undoes. **Ctrl+A**
  selects the line, and goes to the program when it is empty; **Ctrl+X** cuts when text is
  selected, and otherwise goes to the program. **Every other Ctrl+letter** (Ctrl+S, Ctrl+D,
  Ctrl+L, Ctrl+R...) **and the function keys** go to the program or shell, after anything you
  typed. So do **Shift+Enter, Ctrl+Enter and Ctrl+Shift+Enter**, as themselves: in many
  programs, and at PowerShell's prompt, they start a new line. F10 opens the menus, and a key given to an AccessTerm command stays with it. **Escape** and **Shift+Tab** go to the program (Escape
  interrupts Claude Code; Shift+Tab cycles its modes).
- **Number keys** go straight to a program that reads single keys. A "press 1 to 5" menu,
  `choice`, or a Claude Code question waits for one key, not a line, so a digit typed on an
  empty command line is sent to it at once instead of waiting for an Enter it never asked
  for. Backspace on the empty line takes it back. A program that reads a whole line
  (`Read-Host`, Python's `input()`) gets its digits on the command line as usual. AccessTerm
  tells the two apart by asking Windows how the console is reading input at that moment.
  Backspace says which digit it took back. Settings > General turns this off.
- **Ctrl+V** pastes. A single line is inserted for you to look at before it runs. A paste with
  several lines is not flattened onto one -- line breaks carry meaning -- so it is saved as a
  script and the command that runs it is put on the line instead; press Enter to run it, and
  the transcript records exactly what ran. That is only at the shell's prompt: while a program
  is running (Claude Code, a Python prompt), several lines go straight to it as a paste, as in
  any other terminal.

#### Vi-style editing of the command line

Terminal > Vi-Style Command Line Editing (off by default, and remembered) makes the command line
modal. Escape switches to normal mode and says "Normal mode"; i, a, I and A go back to insert
mode. In normal mode, with an optional count: h l 0 ^ $ w b e W B E, f F t T and ; , to move;
x X D, d c y with a motion (dd cc yy for the whole line), C s S Y, r, ~, p P, u and Ctrl+R; and
k j for history, which here does bring the earlier command onto the line. Each move or edit is
spoken. This applies only at PowerShell's own prompt; while a program runs, every key,
Escape included, goes to it.

## Programs that redraw the screen

A terminal is really a grid, and plenty of programs treat it as one: they print something,
move the cursor back up over it, and print it again with a word changed. Every line in the
transcript remembers which screen rows it was built from, and when a program redraws those
rows, the line is rewritten in place. A streamed reply reads as one line that grows, rather
than one copy per frame.

Programs that draw their own interface on the normal screen -- Codex, Claude Code, Gemini,
anything built on Ink, Ratatui or Bubble Tea -- read the same way: what they print above their
input box becomes the transcript, in order, and their input box, menus and status lines are
the last lines, rewritten as they change. Windows' pseudo console sends every row such a
program fills out to the edge as if it ran on into the next one; a row is only joined to the
next when it really ends in text at the edge, so each menu item, rule and status line is a
line of its own, and the padding after it goes. While a program has hidden the cursor (a menu
or a dialog is up), everything it drew is read, and nothing below it. Lines under the cursor
that were drawn earlier keep saying what the screen says, so a menu that closed leaves blank
lines, not its old items -- and blank lines at the very end of the transcript, below the line
you are on, go once they have stayed blank for a moment, so the transcript ends where the
screen's text does. Blank lines a program prints between its messages stay, as on screen.

Clearing the screen (cls, Clear-Host, Ctrl+L) does not clear the transcript: it is a record,
not a screen. Lines already there keep their text, and what comes next starts new lines.
Edit > Clear Transcript empties it. So that a long session stays quick to move around in,
once the transcript passes 100,000 characters its oldest lines are trimmed: only as many as it
takes to be back under the limit, so it always holds as much as the limit allows. The newest
output, and your place in it, stay as they were, and so does everything the output review
shows from them. File >
Settings > General changes the limit or turns this off.

## Command blocks

The transcript is divided into blocks: a prompt, the command you typed, its output, and how it
ended. Blocks are what Alt+Up and Alt+Down move between, what Ctrl+Shift+O copies the output
of.

You do not have to edit your PowerShell profile. AccessTerm starts PowerShell with your profile
as usual and then loads a small integration script of its own (rewritten at every start in
the shell folder beside accessterm.exe) that wraps whatever prompt your profile set up so it reports where
each command starts and ends (the OSC 133 escape sequences), and its exit code. In terminals
AccessTerm runs, it also turns on PSReadLine's screen reader mode and turns off its inline
predictions, which would draw text after the cursor that you never typed. Nothing outside
AccessTerm is changed, and the script runs under any execution policy without changing it.

With the Command Prompt or WSL there are no markers, and the whole transcript is one block;
everything still works, with one thing to work on.

### Turns inside a command

Claude Code marks the start of each turn and prints your question behind a "you:" label. Each
becomes a block nested inside the claude command: Alt+Up and Alt+Down move between turns while
the caret is inside the session, and Ctrl+Shift+O copies that turn's answer.

Inside a turn, Claude Code's screen reader mode starts each message with a label: `you:`,
`claude:`, `thinking:`, `tool:`, `tool error:`, `error:`, `warning:`, `Permission Required:`
and `Cost:`. Alt+Shift+Up and Alt+Shift+Down move between those lines and speak the one you land
on, so you can go through a long turn reply by reply and tool by tool. From the middle of a
message, Alt+Shift+Up goes to its start first. They work while the caret is inside a Claude
Code session, or on the prompt just after one.

## What gets spoken

- AccessTerm sends new output to your screen reader as soon as it has put the screen update
  together. It queues ordinary updates in order. If more than 30 lines arrive in a second and
  a half, or several updates bring more than 60 words in that time, speech catches up by
  interrupting the backlog. It keeps the newest complete lines that fit within 30 lines and
  60 words, always keeping the last line even if it is longer. You can still read everything
  in the transcript.
- In a program's menu that is not full screen (Claude Code's choices, for one), Up and Down
  speak only the item that became selected -- the line that gained the marker, such as > or
  ❯ -- not every line the program redrew. File > Settings turns this off.
- Once you answer a program's question, it is not repeated when it becomes a line with your
  answer after it.
- A line is only spoken when it says something new: blank lines are skipped, and a line
  redrawn with the same text is not repeated. Neither is a line that only moved down the
  screen because a program printed above it, nor one where only numbers or a spinner changed
  -- a timer ticking, a percentage rising -- until its words change ("Working (5s)" is said
  once; "Worked for 8s" is news). Lines that are nothing but drawing (a rule across the
  screen, the border of a box) are not spoken.
- While a reply streams in, AccessTerm groups short fragments into phrases. It can hold
  the last word briefly so that a word arriving in pieces is read whole. A pause of a tenth
  of a second releases the rest, even if the program never prints a line break.
- What a program shows under the line the cursor is on -- the hints and status under an input
  box -- is said once while the program runs, and again only when its words change.
- When a command finishes, the new prompt is spoken, so a command that prints nothing still
  tells you where it left you: after `cd downloads` you hear "PS C:\Users\you\Downloads>".
  It is said once, when the shell has finished drawing it, and what you type after it is not.
  File > Settings > General > Speak the prompt turns this off.
- Your own command coming back is not spoken: the shell prints what you typed, and you typed
  it a moment ago. It is in the transcript, and Alt+Up still speaks it.
- Terminal > Announce Colors (off by default) names colours where they change in new output:
  "(red) error: (normal) no such file", "(white on red) FAIL". Each line starts from the
  normal colour, so a line with no colour named has none. Full-screen programs, and what is
  still being written on the cursor's line, are read without them.
- A line that does not end in punctuation is spoken with a period after it, so lines are heard
  as lines rather than run together: "On branch main. Your branch is up to date." rather than
  "On branch main Your branch is up to date". The transcript itself is left as printed. File >
  Settings > General > Add a period turns this off.
- A command that fails has "exit code 1" (or whichever number) added to what it printed.
- A program's question that waits on the same line -- "Your name:", "Overwrite? [y/N]" -- is
  spoken when it appears. A yes/no prompt is told what Enter alone does: "Press Enter for no."
- A bell speaks "Attention" plus the last line, which is usually what the program is asking. Claude Code's screen reader mode rings it
  when it wants your input. Its sound is Settings > General > Bell sound: the Windows beep,
  none, or any .wav in the sounds folder beside accessterm.exe -- add your own there.
- Moving around the transcript and the command line is read by your screen reader itself, with
  its own settings. AccessTerm speaks only what it does on your behalf: landing on a command,
  recalling history, completing, and the like.

Speech goes to NVDA through its controller client (and to a braille display as a flash
message), to JAWS through its API, and to Narrator or any other screen reader as UI Automation
notifications. Help > About says which is being used.

## Remote access

Terminal > Remote Access (off by default) lets a browser on another computer, or a phone, use
every terminal of this AccessTerm: read the output, type commands, send keys. Whoever signs in
can run anything as you, so it is set up in File > Settings > Remote, and it is guarded:

- **It listens only on the network adapters you tick.** The first time, only Tailscale is
  ticked. Ticking anything else -- your home Wi-Fi, or another VPN, which on a company VPN
  means the whole company -- asks first, and on an adapter other than Tailscale its public
  IPv6 addresses are left out, so the internet at large cannot reach it. Adapters that
  connect later (Tailscale starting after AccessTerm) are picked up within a few seconds.
- **Everything is encrypted (TLS 1.2 or 1.3, with post-quantum key exchange where the browser
  has it).** AccessTerm makes its own certificate the first time, beside its settings
  (remote-cert.pem and remote-key.pem). No authority vouches for it, so the browser warns once:
  check that the fingerprint it shows is the one in Settings > Remote before going on. Or use a
  certificate of your own, such as the one `tailscale cert` makes for your machine's name, and
  there is no warning. Make a New Certificate replaces AccessTerm's.
- **A user name and password**, the password at least 10 characters and stored only as a
  PBKDF2 hash; once it is set, settings.json and the certificate's key can be opened only by
  you. After three wrong tries an address waits 30 seconds, then a minute, and so on up to an
  hour, and an address checks one password at a time. Many failures from anywhere stop
  sign-ins for a while, except from an address you have signed in from. Every sign-in, and
  every failure, is spoken here: "Remote sign-in from 100.101.1.2".
- A session is a random token in a cookie only this page can read or send, good for 12 hours
  unused or a week at most. Sign Out, a new password or user name, or turning remote access off
  ends every session.

Settings > Remote lists the addresses to open, such as https://100.101.102.103:7443/. The page:

- **Terminals**: every tab of every window. Choose one to watch; the one in front here is
  chosen first. New Tab opens one here.
- **Output**: the transcript, one line per line, with each command a heading (H in browse
  mode jumps between them), or the screen of a full-screen program. Each command, and each
  turn of a Claude Code session, is a region, as in the output review: "Command 3", "Turn 2",
  ending with "End of turn 2." and a separator once it is over. It is not in the Tab
  order: read it with the screen reader's browse mode. Alt+End puts you on the newest line,
  and Alt+1 to Alt+0 speak the last line, the 2nd from the end, ... the 10th, as here (blank
  lines and lines of only symbols skipped), from anywhere on the page.
- **New output is spoken**, as AccessTerm would speak it here, through a live region; Speak
  New Output turns that off. It is spoken for the terminal you watch, in front here or not.
  When output floods in, only the newest 30 lines are spoken ("40 lines skipped" first), and
  they interrupt what was still queued, as here.
- **The command line**: Enter sends, Shift+Enter starts a new line; several lines at the
  prompt run as a script, as a paste does here. Up and Down recall what you sent from this
  page, or go to the program while one runs. Ctrl+C (with nothing selected), Ctrl+D and Ctrl+L
  go to the program. So does Escape, but a screen reader in focus mode usually keeps the Escape
  key to leave the field: Ctrl+[ is the terminal's own Escape, and always gets through. A digit
  on an empty line goes straight to a program that reads single keys; Backspace on the empty
  line takes it back. Paste pastes into the field, to look at before sending.
- **Complete**, the button before Send, is Tab: Tab itself moves focus on, so the page never
  traps the keyboard. At PowerShell's prompt the shell completes the line and it comes back to
  the field, completed, and the completed word is spoken (or "No unique completion", with the
  possibilities); focus goes back to the field. Elsewhere the line and a Tab go to the shell,
  which completes it on its own line; the field empties, a moment later the completed word is
  spoken, and what you type next is added to the shell's line when you send it.
- **Send each key as it is typed**: for programs that want keys, not lines. While a
  full-screen program has the screen this is how the field works anyway. Tab still moves
  focus out, so the page never traps you; Tab is on the Keys toolbar.
- **The Keys toolbar**: keys a browser, a phone keyboard or a screen reader would keep for
  itself -- Escape, Tab, Shift+Tab, Ctrl+C, D, Z, L and R, Enter, Backspace, Delete, the
  arrows, Home, End, Page Up and Down, y, n, q and Space. It is one stop in the Tab order;
  the arrow keys move along it. Ctrl and Alt are toggle buttons: press one, then type a key
  (or press a toolbar key) and it goes with Control or Alt.

## Reviewing output as a web page

Terminal > Review Output (Ctrl+Shift+V) opens all of this terminal's output as a web page, which
your screen reader reads in browse mode, the way the NVDA add-on Termview does:

- Every command you ran is a heading, level 1 by default, and so is each turn of a Claude Code
  session, so `1` (or `h`) jumps from one command to the next. Each has its own level, or Off,
  in File > Settings > Output Review.
- Each command, and each turn of a Claude Code session inside it, is a region of the page,
  named "Command 3" or "Turn 2": your screen reader says so as you enter and leave it, and the
  landmark keys (D in NVDA, R in JAWS) jump between them. Each ends with a line saying where
  it ends -- "End of turn 2.", "End of command 3, exit code 1.", or "Turn 4 has not finished."
  while Claude is still answering -- and a separator.
- Lines a keyword matches are headings too, at the keyword's level. There are none to start
  with: add your own, such as "error" at level 2 so `2` goes through the errors, or a regular
  expression `^claude:` so each of Claude's replies in a Claude Code session is one. The
  elements list (NVDA+F7) lists every heading.
- File > Settings > Output Review can put a separator before each colour change (off by
  default), so S in NVDA jumps to where a run of red or green lines starts and ends. A line
  counts as the first colour in it, and lines are never split; commands do not count. The
  remote access page follows the same setting.
- Web and email addresses are links; Enter opens them in your browser or mail program.
- Progress bars, spinners and the borders of tables and boxes are taken out, and a line that
  was nothing but drawing is left out.
- Everything else in browse mode works too: find (Ctrl+F in NVDA, Insert+F in JAWS), say all,
  selecting and copying.

The page has Copy, Refresh and Close buttons at the top, then a summary: where the output came
from, when, and how many lines and headings it has. It opens on its last line, where the newest
output is, so the arrows read back from there; Ctrl+Home goes to the buttons. Ctrl+Shift+C copies all of it, F5 refreshes
it with the output as it is now, and Escape closes it and puts you back in the terminal. The
window is kept, so Ctrl+Shift+V brings it back, refreshed. While a full-screen program has the
screen, the page shows that screen.

Keywords are in File > Settings > Review Keywords. Each has the text to look for, how it is
matched (anywhere in the line, whole word only, wildcard with `*` and `?`, or a regular
expression), a heading level from 1 to 6, and whether it is on. Matching ignores case. When
several headings would apply to one line (a keyword in a command, say), the most prominent
level wins. Expressions are Python's, as in
Termview, so they can look behind and ahead.

File > Settings > Output Review has Termview's other options too:

- **Remove line drawing and progress bars** (on): box borders, block and braille bars and
  spinners, and bracketed ASCII bars such as `[=====>    ]` are taken out; a line that was
  nothing else is left out.
- **Remove dates and times** (on): the timestamps logs open their lines with -- ISO 8601, the
  Python, Java and Go logging defaults, syslog and journalctl, Apache and IIS, dmesg, the date
  column of `ls` and `dir`, and times such as `[22:11:03]` -- so each line is read as its
  message. What only looks like a time stays: `1:30` alone, version numbers, IP addresses, and
  dates inside a name such as `build-2026-09-02.log`.
- **Keep blank lines** (on): a run of blank lines shows as one. Off, there are none.
- **Show line numbers** (off): each line starts with its number on the page.
- **Keep only the most recent lines** (0, for all): when set, the oldest lines are left out,
  and the summary says so.

Commands and their turns are never changed by these; blank lines at the very start and end are
always trimmed.

The page needs the Microsoft Edge WebView2 runtime, which is part of Windows 11 and of current
Windows 10.

## Full-screen programs: vim, nano, less, edit, htop

While a program owns the whole screen, the transcript shows its screen, and the command line
becomes "Program input": every key goes straight to the program, encoded the way terminals
encode it (arrows in whichever mode the program asked for, function keys, Ctrl and Alt
chords). What is spoken follows the program's cursor:

| What you do | What is spoken |
| --- | --- |
| Move one character | The character under the cursor (symbols by name) |
| Move along the line (w, b, e, 0, $, f) | The word the cursor is on |
| Change line (j, k, G, a search, scrolling) | The whole new line |
| Edit at the cursor (x, r, dw) | The character or word now under the cursor |
| Change mode | "Insert mode", "Normal mode" (when vim shows its mode) |
| A message on the last row | The message |
| Start a command or search | "Command", "Search forward", "Search backward" |
| Type in insert mode | Nothing: your screen reader's typing echo covers it |

In Windows Edit, moving through the file skips the line numbers, scrollbar and changing
cursor coordinates. In less, scrolling one row reads the newly revealed line. Moving a
page at a time reads the top line.

Terminal > Full-Screen Programs holds the settings, remembered between launches: Track the
Cursor (off brings back plain row-by-row speech), Process Symbols Inside AccessTerm (on, "how
are you?" is said as "how are you question mark"; off, the text goes to your screen reader
as it is and its own punctuation level decides), Speak the Bell (off by
default: editors ring it at every edge), Indentation (spoken as "indent 4", as tones, or not
at all) and Count Repeated Symbols ("50 hash"). Ctrl+Shift+J, K and H read the line, word and
character at the cursor again; Ctrl+Shift+R repeats the last announcement.

Alt with a letter goes to the program as Meta (nano's M-U), so in a full-screen program use F10
or Alt on its own to reach the menus. A paste (Ctrl+V) goes straight to the program, marked as
a paste when it asked for that, so vim's autoindent stays out of the way. That means Ctrl+V is
not sent to the program itself (vim's block selection, nano's next page); if you need it, give
Paste another key in Key Bindings.

## Settings applied automatically

The shell starts in your home folder with these set, so tools that know how to be screen
reader friendly behave that way: CLAUDE_AX_SCREEN_READER=1 (Claude Code's screen reader
mode), GH_ACCESSIBLE_PROMPTER=1, GH_ACCESSIBLE_COLORS=1 and GH_SPINNER_DISABLED=1 (GitHub
CLI), TERM_PROGRAM=AccessTerm and COLORTERM=truecolor.

Terminal > Shell chooses the shell for new tabs and windows: PowerShell 7 if it is installed
(the default), Windows PowerShell, Command Prompt, or WSL. Colours are not drawn;
they can be spoken instead (see "What gets spoken").

## Settings

File > Settings (Ctrl+,) holds every remembered setting, in tabs; Ctrl+Tab and Ctrl+Shift+Tab
move between them. Nothing changes until OK.

- **General**: the shell for new tabs, where new tabs and windows start (home, the current tab's folder, or a folder you choose), the bell's sound (each plays as you arrow to it), vi-style editing, announcing colours, reading only the selected item
  in a program's menu, speaking the prompt, adding a period to spoken lines, trimming the
  transcript when it passes a number of characters, and sending number keys straight to
  programs that read single keys.
- **Full-Screen Programs**: tracking the cursor, processing symbols inside AccessTerm, the bell, indentation,
  and counting repeated symbols.
- **Output Review**: the heading level of commands, and of turns inside a command (each can be
  Off), marking where each command and turn starts and ends, a separator before each colour change, removing line drawing and dates, blank lines, line numbers, and how many lines to keep.
- **Review Keywords**: the keywords that make lines headings. Add, Edit (or Enter on one),
  Remove, Import and Export. Import opens NVDA's settings folder, where
  Termview keeps termview-keywords.json, and reads that file or any exported one; it then asks
  whether to add the keywords (one you already have takes the imported level) or replace yours
  with them. A regular expression that does not work is left out, and you are told which.
  Export writes Termview's format, so the same file works in Termview too.
- **Key Bindings**: every command and its key. Select one and press Change (or Enter): tick
  Ctrl, Alt and Shift and pick the key from a list, so no key has to be pressed and nothing
  your screen reader catches gets in the way. A key that types needs Ctrl or Alt. If the key
  already belongs to another command, you are asked whether to move it. Remove Key leaves a
  command without one; Reset to Default and Reset All undo changes.
- **Remote**: remote access on or off, the user name and password, the port (7443 by
  default), the network adapters it listens on, a certificate of your own, the fingerprint of
  the certificate in use, and the addresses to open. See "Remote access".

### Portable

AccessTerm is portable: it keeps everything it writes in its own folder, beside
accessterm.exe -- settings.json, the PowerShell integration script (shell), and the output
review's browser cache (webview). Copy the folder to another machine or a USB stick and it
comes with its settings, and two copies in two folders keep separate settings. Nothing is
written to the registry. Only when its folder cannot be written to (under Program Files, for
one) does it use %APPDATA%\AccessTerm instead; settings saved there by an earlier version are
brought into the folder the first time.

`accessterm --import-keywords <file>` adds a keyword file's keywords to that copy's settings
from the command line (`--replace` to replace them), and lists the result.

## Installing a build

`.\deploy.ps1` builds a release (into CARGO_TARGET_DIR, when that is set, as cargo does) and copies accessterm.exe, nvdaControllerClient.dll, the sounds folder, this
README and the licence to %USERPROFILE%\stuff\software\accessterm. `-NoBuild` copies the
last build; `-Destination <folder>` copies somewhere else. Close AccessTerm running from there
first: Windows will not replace a running program.

## Diagnostics

- ACCESSTERM_LOG=<file> appends every byte read from the terminal to that file, exactly as it
  arrived; ACCESSTERM_HEXLOG=<file> (or <log>.hex) records both directions in hex, with times.
- ACCESSTERM_SPEECH_LOG=<file> writes announcements to that file instead of speaking them.
- `accessterm --replay <file>` runs a raw log through the transcript and prints the result;
  `accessterm --replay-timed <hexlog>` replays a hex log with its timing, as the app would have
  gathered it into updates, and prints what would have been spoken and the transcript.
- `accessterm --drive <script>` runs your shell without a window and types what a script says
  into it -- `line <text>`, `type <text>`, `key <name> [count]`, `raw <text with \e \r \xNN>`,
  `wait <ms>`, `until <ms> <text>`, `dump [label]`, `log <file>` -- printing the screen, the
  transcript changes and what would have been spoken at each `dump`. ACCESSTERM_DRIVE_DEBUG=1
  adds every line rewritten or added. How a misbehaving program is watched step by step.
- `accessterm --selftest` runs your shell through the whole pipeline without a window, types a
  few commands into it, and prints the transcript, the command blocks and what would be said.
- ACCESSTERM_SELFTEST_SETTINGS=<file> opens File > Settings, writes every control on every tab
  to that file, and cancels it.
- On the Mac, ACCESSTERM_SELFTEST_WINDOW=<script> opens a window nobody sees, presses the keys the
  script says, and writes what has focus and what the terminal holds to <script>.out: see
  src/mac/window_test.rs. ACCESSTERM_DATA_DIR=<folder> keeps settings apart while trying things.
- ACCESSTERM_SELFTEST_REVIEW=<file> opens the output review on sample output, writes what the
  page holds (headings, links) and whether its buttons reach the app to that file, and quits.
- ACCESSTERM_REMOTE_LOG=<file> notes remote access connections that fail before a request.
- ACCESSTERM_NEW_INSTANCE=1 starts a separate AccessTerm even when one is running.
- `cargo run --example modeprobe -- "<command line>" <seconds> <file>` reports, twice a second,
  whether a program in a pseudo console reads lines or single keys (run it detached from a
  console, as with Start-Process -WindowStyle Hidden).

## Building

You need Rust (stable, MSVC toolchain), Visual Studio's C++ build tools, CMake and LLVM (for
libclang). Then:

```
set LIBCLANG_PATH=C:\Program Files\LLVM\bin
cargo build --release
```

The first build compiles wxWidgets and takes a while. The program is
target\release\accessterm.exe; keep nvdaControllerClient.dll next to it (the build copies it
there) for NVDA speech.

## Known limitations

- The terminal is a fixed 160 columns by 50 rows.
- After the transcript reaches several million characters it keeps growing, but slowly; restart
  for a fresh one.
- An emoji typed on the command line is drawn by the console host as blanks in the echoed
  command, so the command recorded for that block shows blanks there; the command itself runs
  correctly.

## Credits

AccessTerm for the Mac is by allisonfm85, with cursor-aware speech for full-screen programs,
the re-read commands, bracketed paste, tmux support and vi-style editing contributed by
saxomagic. NVDA's controller client is by NV Access, under the LGPL 2.1 (see
vendor\nvda\license.txt).

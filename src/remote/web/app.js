// AccessTerm remote: the terminals of an AccessTerm, in a browser.
//
// The server sends each watched terminal's transcript as line changes (line numbers count from
// the first line there ever was, so trimming the oldest does not move them), the screen of a
// full-screen program, and what AccessTerm would speak, which goes to a live region here.
// Keys a browser or a screen reader would otherwise keep for itself -- Escape, Control+C, Tab
// -- are on the Keys toolbar as well.
'use strict';

(function () {
  const $ = (id) => document.getElementById(id);
  const tabsList = $('tabs');
  const heading = $('terminal-heading');
  const stateText = $('terminal-state');
  const transcript = $('transcript');
  const screen = $('screen');
  const field = $('command');
  const fieldLabel = $('command-label');
  const sendButton = $('send');
  const completeButton = $('complete');
  const form = $('command-form');
  const connection = $('connection');
  const speech = $('speech');
  const urgentSpeech = $('speech-urgent');
  const directBox = $('direct');
  const speakBox = $('speak');
  const keysBar = $('keys');

  const MAX_LINES = 3000;
  // Output is gathered this long before it is spoken, so a burst is one announcement...
  const SPEECH_GATHER_MS = 150;
  // ...and while it floods in (more than FLOOD_LINES in FLOOD_WINDOW_MS) a little longer, and
  // only the newest lines are spoken, interrupting the stale ones: what is heard stays current,
  // as on the desktop.
  const FLOOD_GATHER_MS = 400;
  const FLOOD_WINDOW_MS = 1500;
  const FLOOD_LINES = 30;
  const NO_STATE = { running: false, keys: false, full_screen: false, exited: false };

  let socket = null;
  let retryDelay = 1000;
  let tabs = [];
  const tabItems = new Map();   // terminal id -> its <li>
  let watching = null;          // the terminal id shown
  let base = 0;                 // absolute number of lines[0]
  let lines = [];               // text of each line, as shown
  let elements = [];            // the element of each line
  let sections = [];            // commands and turns: { kind, start, end, name, end_text }
  let breaks = new Set();       // numbers of the lines a separator goes before
  const rules = new Map();      // number -> its separator on the page
  const placed = new Map();     // 'kind:start' -> { node, end } for the sections on the page
  let screenRows = null;
  let state = NO_STATE;
  let sentAhead = '';           // digits sent straight to the program since the field was empty
  const sticky = { ctrl: false, alt: false };
  const history = new Map();    // per terminal: commands sent from here
  let historyIndex = null;
  let historyDraft = '';
  let pendingSpeech = [];
  let speechTimer = null;
  const spokenAt = [];          // when recent lines were spoken, to tell a trickle from a flood
  let completion = null;        // the completion asked for: { sent, timer }

  // -- Connection ---------------------------------------------------------------------------

  function setConnection(text) {
    if (connection.textContent !== text) connection.textContent = text;
  }

  function send(message) {
    if (socket && socket.readyState === WebSocket.OPEN) {
      socket.send(JSON.stringify(message));
      return true;
    }
    setConnection('Not connected: that was not sent.');
    return false;
  }

  function connect() {
    socket = new WebSocket(`wss://${location.host}/ws`);
    let opened = false;
    socket.addEventListener('open', () => {
      opened = true;
      retryDelay = 1000;
      setConnection('Connected.');
      if (watching !== null) send({ t: 'watch', tab: watching });
    });
    socket.addEventListener('message', (event) => {
      let message;
      try { message = JSON.parse(event.data); } catch (e) { return; }
      receive(message);
    });
    socket.addEventListener('close', () => {
      socket = null;
      // Signed out, or the server is away: the page itself says which.
      fetch('/', { redirect: 'manual', cache: 'no-store', credentials: 'same-origin' })
        .then((response) => {
          if (response.type === 'opaqueredirect' || response.status === 303) {
            location.href = '/login?expired';
          } else {
            retry(opened);
          }
        })
        .catch(() => retry(opened));
    });
  }

  function retry(wasOpen) {
    const seconds = Math.round(retryDelay / 1000);
    const when = seconds === 1 ? 'in 1 second' : `in ${seconds} seconds`;
    setConnection(wasOpen ? `Disconnected. Trying again ${when}.` : `Cannot reach AccessTerm. Trying again ${when}.`);
    setTimeout(connect, retryDelay);
    retryDelay = Math.min(retryDelay * 2, 15000);
  }

  function receive(m) {
    switch (m.t) {
      case 'tabs': showTabs(m.tabs); break;
      case 'reset': if (m.tab === watching) reset(m); break;
      case 'trim': if (m.tab === watching) trim(m.base); break;
      case 'cut': if (m.tab === watching) cut(m.at); break;
      case 'lines': if (m.tab === watching) changeLines(m); break;
      case 'sections': if (m.tab === watching) setSections(m.sections); break;
      case 'breaks': if (m.tab === watching) changeBreaks(m); break;
      case 'screen': if (m.tab === watching) showScreen(m.screen); break;
      case 'state': if (m.tab === watching) setState(m); break;
      case 'speak': if (m.tab === watching) speak(m.lines); break;
      case 'completed': if (m.tab === watching) completed(m); break;
      case 'signed_out': location.href = '/login?expired'; break;
    }
  }

  // -- Terminals ----------------------------------------------------------------------------

  function tabName(tab) {
    const multiWindow = tabs.some((t) => t.window > 1);
    let name = tab.title || 'Terminal';
    if (multiWindow) name += `, window ${tab.window}`;
    if (tab.exited) name += ', exited';
    else if (tab.busy) name += ', running';
    return name;
  }

  // The list is changed in place, so a screen reader on one of its buttons stays there and is
  // not told it again every time a command starts or ends somewhere.
  function showTabs(list) {
    tabs = list;
    const ids = new Set(list.map((t) => t.id));
    let lostFocus = false;
    for (const [id, item] of tabItems) {
      if (!ids.has(id)) {
        if (item.contains(document.activeElement)) lostFocus = true;
        item.remove();
        tabItems.delete(id);
      }
    }
    list.forEach((tab, index) => {
      let item = tabItems.get(tab.id);
      if (!item) {
        item = document.createElement('li');
        const button = document.createElement('button');
        button.type = 'button';
        button.addEventListener('click', () => watch(tab.id, true));
        item.append(button);
        tabItems.set(tab.id, item);
      }
      const button = item.firstElementChild;
      const name = tabName(tab);
      if (button.textContent !== name) button.textContent = name;
      if (tab.id === watching) button.setAttribute('aria-current', 'true');
      else button.removeAttribute('aria-current');
      if (tabsList.children[index] !== item) tabsList.insertBefore(item, tabsList.children[index] || null);
    });

    const current = list.find((t) => t.id === watching);
    if (watching !== null && !current) {
      // The terminal being watched closed. Another is chosen, and said, so nothing typed next
      // goes somewhere unexpected.
      watching = null;
      clearOutput();
      field.value = '';
      const pick = list.find((t) => t.selected && t.window === 1) || list[0];
      if (pick) {
        watch(pick.id, false);
        announce(`The terminal you were watching was closed. Now watching ${pick.title || 'terminal'}.`);
      } else {
        heading.textContent = 'No terminals';
        document.title = 'AccessTerm remote';
        announce('The terminal you were watching was closed. There are no others.');
      }
      if (lostFocus || document.activeElement === document.body) heading.focus();
    } else if (current) {
      setHeading(current);
    }
    if (watching === null && list.length > 0) {
      const remembered = Number(sessionStorage.getItem('accessterm-tab'));
      const pick = list.find((t) => t.id === remembered) || list.find((t) => t.selected && t.window === 1) || list[0];
      watch(pick.id, false);
    }
  }

  function setHeading(tab) {
    const text = tab.title || 'Terminal';
    if (heading.textContent !== text) heading.textContent = text;
    document.title = `${text} - AccessTerm remote`;
  }

  function watch(id, chosen) {
    if (id === watching) {
      if (chosen) announce(`Already watching ${heading.textContent}.`);
      return;
    }
    watching = id;
    sessionStorage.setItem('accessterm-tab', String(id));
    historyIndex = null;
    sentAhead = '';
    endCompletion();
    // What this terminal is doing comes with it; until then, nothing is assumed.
    state = NO_STATE;
    stateText.textContent = '';
    updateFieldMode();
    clearOutput();
    for (const [tabId, item] of tabItems) {
      const button = item.firstElementChild;
      if (tabId === id) button.setAttribute('aria-current', 'true');
      else button.removeAttribute('aria-current');
    }
    const tab = tabs.find((t) => t.id === id);
    if (tab) setHeading(tab);
    send({ t: 'watch', tab: id });
    if (chosen && tab) announce(`Watching ${tab.title || 'terminal'}.`);
  }

  // -- The transcript -----------------------------------------------------------------------

  function clearOutput() {
    base = 0;
    lines = [];
    elements = [];
    sections = [];
    breaks = new Set();
    rules.clear();
    placed.clear();
    transcript.replaceChildren();
    showScreen(null);
  }

  function nearEnd(box) {
    return box.scrollHeight - box.scrollTop - box.clientHeight < 40;
  }

  // The server sends each line as the output review shows it: null when the review leaves
  // it out (drawing or a timestamp and nothing else, or a blank line), its text, or
  // [text, level] for a command, a turn or a line a keyword matches, a heading of that level.
  function lineText(value) {
    if (value === null) return '';
    return Array.isArray(value) ? value[0] : value;
  }

  function lineElement(number, value) {
    const level = Array.isArray(value) ? Math.min(Math.max(Number(value[1]) || 1, 1), 6) : 0;
    const element = document.createElement(level ? `h${level}` : 'div');
    element.className = 'line';
    element.dataset.n = number;
    element.textContent = lineText(value);
    // A line left out stays, hidden, so line numbers and regions still count it.
    if (value === null) element.hidden = true;
    return element;
  }

  function sameKind(element, value) {
    const tag = Array.isArray(value) ? `H${Math.min(Math.max(Number(value[1]) || 1, 1), 6)}` : 'DIV';
    return element.tagName === tag && element.hidden === (value === null);
  }

  function reset(m) {
    const follow = nearEnd(transcript) || lines.length === 0;
    base = m.base;
    lines = m.lines.map(lineText);
    elements = m.lines.map((value, i) => lineElement(base + i, value));
    sections = [];
    breaks = new Set(m.breaks || []);
    rules.clear();
    placed.clear();
    transcript.replaceChildren(...elements);
    limitLines();
    setSections(m.sections);
    showScreen(m.screen);
    if (m.title) heading.textContent = m.title;
    if (follow) transcript.scrollTop = transcript.scrollHeight;
  }

  function trim(newBase) {
    const drop = Math.min(Math.max(newBase - base, 0), lines.length);
    for (const element of elements.slice(0, drop)) element.remove();
    lines.splice(0, drop);
    elements.splice(0, drop);
    base = newBase;
    // A command or turn with none of its lines left goes too.
    for (const [key, p] of placed) {
      if (!p.node.querySelector('.line')) {
        p.node.remove();
        placed.delete(key);
      }
    }
    layoutBreaks();
  }

  // Blank lines went from the end: they leave the page. Reading that was in them goes on
  // from the last line left. The regions stay, for the lines that come next.
  function cut(at) {
    const keep = Math.min(Math.max(at - base, 0), lines.length);
    const gone = elements.slice(keep);
    const hadFocus = gone.some((element) => element.contains(document.activeElement));
    for (const element of gone) element.remove();
    lines.splice(keep);
    elements.splice(keep);
    layoutBreaks();
    if (hadFocus && elements.length) {
      const last = elements[elements.length - 1];
      last.tabIndex = -1;
      last.focus({ preventScroll: true });
    }
  }

  // -- Commands and turns as regions ----------------------------------------------------------
  //
  // Each command, and each turn of a Claude Code session inside it, is a region named
  // "Command 3" or "Turn 2", so a screen reader says so on the way in and out, and once it is
  // over it ends with a line saying so ("End of turn 2.") and a separator. Lines are moved
  // into their regions, never made again, so a reading position in them survives; only the
  // last lines move, as a region begins or ends.

  function sectionKey(s) {
    return `${s.kind}:${s.start}`;
  }

  // Where a line goes: the innermost region on the page that it falls in.
  function containerFor(number) {
    let found = transcript;
    for (const s of sections) {
      const p = placed.get(sectionKey(s));
      if (p && s.start <= number && (s.end === null || number < s.end)) found = p.node;
    }
    return found;
  }

  function endMark(text) {
    const said = document.createElement('p');
    said.className = 'end';
    said.textContent = text || '';
    return { said, rule: document.createElement('hr') };
  }

  // Puts a region on the page around the lines it holds, which are all in the region it
  // falls in. False if they are not, and the regions have to be laid out again.
  function placeSection(s) {
    const parent = containerFor(s.start);
    const from = Math.max(s.start - base, 0);
    const to = s.end === null ? elements.length : Math.min(Math.max(s.end - base, 0), elements.length);
    const inside = elements.slice(from, Math.max(from, to));
    if (inside.some((e) => e.parentNode !== parent)) return false;
    const node = document.createElement('section');
    node.className = s.kind;
    node.setAttribute('aria-label', s.name);
    if (inside.length) inside[0].before(node); else parent.append(node);
    node.append(...inside);
    const p = { node, end: null };
    if (s.end !== null) {
      p.end = endMark(s.end_text);
      node.append(p.end.said, p.end.rule);
    }
    placed.set(sectionKey(s), p);
    return true;
  }

  // Every region again, from lines laid out flat.
  function layoutSections(list) {
    sections = list;
    placed.clear();
    transcript.replaceChildren(...elements);
    for (const s of list) placeSection(s);
  }

  function applySections(list) {
    // A region whose lines were all trimmed from this page stays off it.
    const next = (list || []).filter((s) => s.end === null || s.end > base);
    const keys = new Set(next.map(sectionKey));
    for (const key of placed.keys()) {
      if (!keys.has(key)) { layoutSections(next); return; }
    }
    sections = next;
    // Ends first, innermost first: the lines past a region's end move out after it, and it
    // says where it ended.
    for (let k = next.length - 1; k >= 0; k--) {
      const s = next[k];
      const p = placed.get(sectionKey(s));
      if (!p) continue;
      if (p.node.getAttribute('aria-label') !== s.name) p.node.setAttribute('aria-label', s.name);
      if (s.end === null) {
        if (p.end) { layoutSections(next); return; }
        continue;
      }
      if (!p.end) {
        const past = Array.from(p.node.children).filter((e) => e.classList.contains('line') && Number(e.dataset.n) >= s.end);
        if (past.length) p.node.after(...past);
        p.end = endMark(s.end_text);
        p.node.append(p.end.said, p.end.rule);
      }
      if (p.end.said.textContent !== s.end_text) p.end.said.textContent = s.end_text;
    }
    // New regions take in their lines.
    for (const s of next) {
      if (placed.has(sectionKey(s))) continue;
      if (!placeSection(s)) { layoutSections(next); return; }
    }
  }

  function setSections(list) {
    const follow = nearEnd(transcript);
    // A line that is moved loses focus: give it back.
    const focused = document.activeElement;
    applySections(list);
    layoutBreaks();
    if (focused && focused !== document.activeElement && transcript.contains(focused)) focused.focus({ preventScroll: true });
    if (follow) transcript.scrollTop = transcript.scrollHeight;
  }

  // A separator right before each line where the colour changes, wherever the line is now:
  // lines move as regions begin and end, and their separators are put back beside them.
  function layoutBreaks() {
    for (const [number, rule] of rules) {
      if (!breaks.has(number) || !elements[number - base]) {
        rule.remove();
        rules.delete(number);
      }
    }
    for (const number of breaks) {
      const element = elements[number - base];
      if (!element) continue;
      let rule = rules.get(number);
      if (rule && rule.nextSibling === element) continue;
      if (!rule) {
        rule = document.createElement('hr');
        rules.set(number, rule);
      }
      element.before(rule);
    }
    for (const [number, rule] of rules) {
      // One is enough where a region has just ended with its own.
      const before = rule.previousElementSibling;
      rule.hidden = !!before && before.tagName === 'SECTION' && before.lastElementChild?.tagName === 'HR';
    }
  }

  function changeBreaks(m) {
    const follow = nearEnd(transcript);
    for (const number of m.remove) breaks.delete(number);
    for (const number of m.add) breaks.add(number);
    layoutBreaks();
    if (follow) transcript.scrollTop = transcript.scrollHeight;
  }

  function limitLines() {
    if (lines.length > MAX_LINES) trim(base + lines.length - MAX_LINES);
  }

  function changeLines(m) {
    const follow = nearEnd(transcript);
    for (const [number, value] of m.set) {
      const i = number - base;
      if (i >= 0 && i < lines.length) {
        lines[i] = lineText(value);
        if (sameKind(elements[i], value)) {
          elements[i].textContent = lines[i];
        } else {
          // Became a heading, or stopped being one: a new element in its place, keeping focus.
          const element = lineElement(number, value);
          const hadFocus = elements[i] === document.activeElement;
          elements[i].replaceWith(element);
          elements[i] = element;
          if (hadFocus) { element.tabIndex = -1; element.focus(); }
        }
      }
    }
    if (m.append.length) {
      m.append.forEach((value, k) => {
        const element = lineElement(m.at + k, value);
        lines.push(lineText(value));
        elements.push(element);
        containerFor(m.at + k).append(element);
      });
      limitLines();
    }
    layoutBreaks();
    if (follow) transcript.scrollTop = transcript.scrollHeight;
  }

  function showScreen(rows) {
    screenRows = rows;
    const showing = rows ? screen : transcript;
    const hiding = rows ? transcript : screen;
    // Focus inside what is about to be hidden moves to what is shown instead of being lost.
    const moveFocus = hiding.contains(document.activeElement);
    hiding.hidden = true;
    showing.hidden = false;
    if (!rows) {
      screen.replaceChildren();
    } else {
      // Rows that did not change keep their elements, so a reading position survives.
      const existing = screen.children;
      rows.forEach((text, i) => {
        let row = existing[i];
        if (!row) {
          row = document.createElement('div');
          row.className = 'row';
          screen.append(row);
        }
        if (row.textContent !== text) row.textContent = text;
      });
      while (existing.length > rows.length) existing[existing.length - 1].remove();
    }
    if (moveFocus) showing.focus();
  }

  function goToEnd() {
    const box = screenRows ? screen : transcript;
    // Lines, not the regions they may be in.
    const children = screenRows ? Array.from(box.children) : elements.slice();
    const last = children.reverse().find((e) => e.textContent.trim() !== '') || children[0];
    box.scrollTop = box.scrollHeight;
    if (last) {
      last.tabIndex = -1;
      last.focus();
    } else {
      announce('No output yet.');
    }
  }

  // A line without the box it is drawn in: box-drawing characters, bars and spaces at
  // either end (as strip_frame in tab.rs).
  function stripFrame(text) {
    return text.replace(/^[\s|─-╿]+|[\s|─-╿]+$/g, '');
  }

  // The nth line from the end that has words in it, skipping blank lines and lines drawn
  // only from symbols, as Alt+1 to Alt+0 do in AccessTerm.
  function recentLine(n) {
    const source = screenRows || lines;
    let found = 0;
    for (let i = source.length - 1; i >= 0; i--) {
      const text = stripFrame(source[i]);
      if (!/[\p{L}\p{N}]/u.test(text)) continue;
      found += 1;
      if (found === n) return text.replace(/ {2,}/g, ' ');
    }
    return null;
  }

  function readRecent(n) {
    announce(recentLine(n) ?? `No line ${n}`, true);
  }

  // Alt+End and Alt+1 to Alt+0, from anywhere on the page. They are caught before the
  // command line sees them, so in direct mode they are not sent to the program either. By
  // physical key, so they are the same on every keyboard layout; AltGr (Ctrl+Alt) is left
  // alone, as it types characters.
  document.addEventListener('keydown', (event) => {
    if (!event.altKey || event.ctrlKey || event.shiftKey || event.metaKey) return;
    if (event.key === 'End') {
      event.preventDefault();
      event.stopPropagation();
      goToEnd();
      return;
    }
    const digit = /^Digit([0-9])$/.exec(event.code);
    if (digit) {
      event.preventDefault();
      event.stopPropagation();
      readRecent(Number(digit[1]) || 10);
    }
  }, true);

  // -- State --------------------------------------------------------------------------------

  function setState(m) {
    const was = state;
    state = m;
    if (!m.keys) sentAhead = '';
    let text;
    if (m.exited) text = 'The shell has exited.';
    else if (m.full_screen) text = 'A full-screen program has the screen. Keys go straight to it.';
    else if (m.running && m.keys) text = 'A program is running and reads single keys: digits go to it at once.';
    else if (m.running) text = 'A program is running.';
    else text = 'At the shell prompt.';
    if (stateText.textContent !== text) stateText.textContent = text;
    if (was.full_screen !== m.full_screen || was.exited !== m.exited) updateFieldMode();
    // The state line is not live. What changes how typing works is said, unless the output
    // being spoken says it already.
    if (m.exited && !was.exited) announce('The shell has exited.');
    else if (m.full_screen !== was.full_screen && was !== NO_STATE && !speakBox.checked) {
      announce(m.full_screen ? 'Full-screen program started. Keys go straight to it.' : 'Back to the command line.');
    }
  }

  function direct() {
    return directBox.checked || state.full_screen;
  }

  // An exited shell's field stays in the Tab order, read-only, so focus is never dropped.
  function updateFieldMode() {
    fieldLabel.textContent = direct() ? 'Program input (keys go straight to the program)' : 'Command line';
    field.setAttribute('enterkeyhint', direct() ? 'enter' : 'send');
    field.readOnly = !!state.exited;
    field.setAttribute('aria-disabled', String(!!state.exited));
    sendButton.setAttribute('aria-disabled', String(!!state.exited));
    completeButton.setAttribute('aria-disabled', String(!!state.exited));
  }

  directBox.addEventListener('change', () => {
    updateFieldMode();
    announce(directBox.checked ? 'Each key now goes straight to the program.' : 'Keys go to the command line, Enter sends.');
  });

  // -- Speech -------------------------------------------------------------------------------

  // Says something in the app's words: a choice made, a problem. `urgent` interrupts.
  function announce(text, urgent) {
    const region = urgent ? urgentSpeech : speech;
    const item = document.createElement('div');
    item.textContent = text;
    region.append(item);
    while (region.childElementCount > 8) region.firstElementChild.remove();
    // Old items go after a while: a screen reader that reads the region finds it short.
    setTimeout(() => { if (item.parentNode === region && region.lastElementChild !== item) item.remove(); }, 15000);
  }

  function flooding(now) {
    while (spokenAt.length && now - spokenAt[0] > FLOOD_WINDOW_MS) spokenAt.shift();
    return spokenAt.length + pendingSpeech.length > FLOOD_LINES;
  }

  // What AccessTerm would speak, gathered for a moment, so a burst is one announcement; in a
  // flood only the newest lines are spoken, and they interrupt the backlog.
  function speak(newLines) {
    if (!speakBox.checked) return;
    pendingSpeech.push(...newLines);
    if (speechTimer) return;
    speechTimer = setTimeout(flushSpeech, flooding(Date.now()) ? FLOOD_GATHER_MS : SPEECH_GATHER_MS);
  }

  function flushSpeech() {
    speechTimer = null;
    const now = Date.now();
    const flood = flooding(now);
    const skipped = Math.max(0, pendingSpeech.length - FLOOD_LINES);
    const batch = pendingSpeech.slice(-FLOOD_LINES);
    pendingSpeech = [];
    for (let i = 0; i < Math.min(batch.length, FLOOD_LINES + 1); i++) spokenAt.push(now);
    if (!batch.length) return;
    const text = (skipped ? `${skipped} lines skipped. ` : '') + batch.join(' ');
    announce(text, flood);
  }

  // Off unless turned on here; the choice is kept for next time, in this browser.
  speakBox.checked = localStorage.getItem('accessterm-speak') === 'on';
  speakBox.addEventListener('change', () => {
    localStorage.setItem('accessterm-speak', speakBox.checked ? 'on' : 'off');
    if (!speakBox.checked) { pendingSpeech = []; }
    announce(speakBox.checked ? 'Speaking new output.' : 'New output is not spoken.');
  });

  // -- Sending ------------------------------------------------------------------------------

  function sendKey(key, mods) {
    if (watching === null) { announce('Choose a terminal first.'); return; }
    send({ t: 'key', tab: watching, key, ctrl: !!mods.ctrl, alt: !!mods.alt, shift: !!mods.shift });
  }

  function sendText(text) {
    if (watching === null || text === '') return;
    send({ t: 'text', tab: watching, text });
  }

  function releaseSticky() {
    for (const name of ['ctrl', 'alt']) {
      if (sticky[name]) {
        sticky[name] = false;
        keysBar.querySelector(`[data-modifier="${name}"]`).setAttribute('aria-pressed', 'false');
      }
    }
  }

  // A digit straight to a program reading single keys.
  function sendAhead(digit) {
    sentAhead += digit;
    sendText(digit);
  }

  // Backspace on the empty field takes back a digit sent ahead, and says so.
  function takeBack() {
    const digit = sentAhead.slice(-1);
    sentAhead = sentAhead.slice(0, -1);
    sendKey('Backspace', {});
    announce(`${digit} taken back.`);
  }

  form.addEventListener('submit', (event) => {
    event.preventDefault();
    submit();
  });

  function submit() {
    if (watching === null) { announce('Choose a terminal first.'); return; }
    if (state.exited) { announce('The shell has exited. Choose another terminal, or open a new tab.'); return; }
    if (direct()) {
      sendKey('Enter', {});
      field.focus();
      return;
    }
    const text = field.value;
    if (!send({ t: 'line', tab: watching, text })) return;
    const list = history.get(watching) || [];
    const trimmed = text.trim();
    if (trimmed && !state.running && list[list.length - 1] !== trimmed) list.push(trimmed);
    history.set(watching, list);
    historyIndex = null;
    sentAhead = '';
    field.value = '';
    field.focus();
  }

  // -- Completion ---------------------------------------------------------------------------

  // Tab cannot complete in the field: it has to move focus on, or the page would trap the
  // keyboard. The Complete button does it instead, and focus goes back to the field.
  //
  // At PowerShell's prompt AccessTerm has the shell complete the line and hands it back,
  // completed, to the field ("line"). Elsewhere the line and a Tab go to the shell, which
  // completes it on its own line ("shell"); a moment later the line is read from the output.
  const COMPLETION_SETTLE_MS = 250;
  const COMPLETION_TIMEOUT_MS = 4000;

  function endCompletion() {
    if (completion) clearTimeout(completion.timer);
    completion = null;
  }

  function complete() {
    if (watching === null) { announce('Choose a terminal first.'); return; }
    if (state.exited) { announce('The shell has exited. Choose another terminal, or open a new tab.'); return; }
    field.focus();
    endCompletion();
    if (direct()) {
      // Keys go straight to the program: Tab does too, and the line it is on is read.
      if (!send({ t: 'key', tab: watching, key: 'Tab', ctrl: false, alt: false, shift: false })) return;
      completion = { sent: '', timer: setTimeout(() => { endCompletion(); readCompletedLine(''); }, COMPLETION_SETTLE_MS) };
      return;
    }
    const text = field.value;
    if (!send({ t: 'complete', tab: watching, text, cursor: field.selectionEnd })) return;
    completion = {
      sent: text,
      timer: setTimeout(() => { endCompletion(); announce('The shell did not answer.', true); }, COMPLETION_TIMEOUT_MS),
    };
  }

  function completed(m) {
    if (!completion) return;
    const sent = completion.sent;
    endCompletion();
    if (m.kind === 'line') {
      field.value = m.buffer;
      const caret = Math.min(m.cursor, field.value.length);
      field.setSelectionRange(caret, caret);
      historyIndex = null;
      announce(m.said || 'No unique completion.', true);
    } else if (m.kind === 'shell') {
      // The line is the shell's now: the field empties, and Enter sends what is added to it.
      field.value = '';
      historyIndex = null;
      completion = { sent, timer: setTimeout(() => { endCompletion(); readCompletedLine(sent); }, COMPLETION_SETTLE_MS) };
    } else {
      announce('The shell did not answer.', true);
    }
  }

  // Says what the shell completed on its line: the word the line now ends in, or the whole
  // line if what was sent cannot be found in it.
  function readCompletedLine(sent) {
    const line = recentLine(1);
    if (line === null) { announce('No output yet.', true); return; }
    const typed = sent.trim();
    const at = typed ? line.lastIndexOf(typed) : -1;
    if (at < 0) { announce(line, true); return; }
    const rest = line.slice(at).trim();
    if (rest === typed) { announce('No unique completion.', true); return; }
    const words = rest.split(/\s+/);
    announce(words[words.length - 1], true);
  }

  completeButton.addEventListener('click', complete);
  // A tap keeps the phone keyboard up: the field keeps focus.
  completeButton.addEventListener('pointerdown', (event) => {
    if (event.pointerType === 'touch' && document.activeElement === field) event.preventDefault();
  });

  // Up and Down through what was sent from here. The screen reader reads the field as it
  // changes; only the ends are said here.
  function recall(older) {
    const list = history.get(watching) || [];
    if (!list.length) { announce('No history.'); return; }
    if (historyIndex === null) {
      if (!older) { announce('End of history.'); return; }
      historyDraft = field.value;
      historyIndex = list.length - 1;
    } else if (older) {
      if (historyIndex === 0) { announce('Start of history.'); return; }
      historyIndex -= 1;
    } else if (historyIndex + 1 < list.length) {
      historyIndex += 1;
    } else {
      historyIndex = null;
    }
    field.value = historyIndex === null ? historyDraft : list[historyIndex];
    field.setSelectionRange(field.value.length, field.value.length);
    if (field.value === '') announce('blank');
  }

  // Keys named the way AccessTerm takes them.
  const NAMED = {
    ArrowUp: 'Up', ArrowDown: 'Down', ArrowLeft: 'Left', ArrowRight: 'Right',
    Home: 'Home', End: 'End', PageUp: 'PageUp', PageDown: 'PageDown',
    Insert: 'Insert', Delete: 'Delete', Enter: 'Enter', Backspace: 'Backspace',
    Escape: 'Escape', Tab: 'Tab',
  };
  for (let n = 1; n <= 12; n++) NAMED[`F${n}`] = `F${n}`;

  function isPaste(event) {
    const key = event.key.toLowerCase();
    return ((event.ctrlKey || event.metaKey) && key === 'v') || (event.shiftKey && event.key === 'Insert');
  }

  // Ctrl+[ is the terminal's own Escape: it works where a screen reader keeps the Escape key
  // for itself, to leave the field.
  function isCtrlBracket(event) {
    return event.ctrlKey && !event.altKey && (event.key === '[' || event.code === 'BracketLeft');
  }

  field.addEventListener('keydown', (event) => {
    if (event.isComposing || event.key === 'Process' || event.key === 'Unidentified') return;
    if (isPaste(event)) return; // Pastes into the field, as usual.
    if (event.metaKey) return;
    // AltGr arrives as Ctrl+Alt: it is how @ \ | [ ] { } ~ and € are typed on many keyboards,
    // and those are characters, not chords.
    const altGr = event.getModifierState && event.getModifierState('AltGraph');
    const mods = { ctrl: event.ctrlKey || sticky.ctrl, alt: event.altKey || sticky.alt, shift: event.shiftKey };
    if (!altGr && isCtrlBracket(event)) {
      event.preventDefault();
      sentAhead = '';
      sendKey('Escape', {});
      return;
    }

    if (direct()) {
      if (altGr) return;
      // Tab without modifiers still moves focus, so the page is never a trap: the Keys
      // toolbar sends Tab.
      if (event.key === 'Tab' && !event.ctrlKey && !event.altKey) return;
      const named = NAMED[event.key];
      if (named) {
        event.preventDefault();
        sendKey(named, mods);
        releaseSticky();
        return;
      }
      if (event.key.length === 1 && (mods.ctrl || mods.alt)) {
        event.preventDefault();
        sendKey(event.key, mods);
        releaseSticky();
      }
      return; // Characters arrive as input events.
    }

    // A sticky Ctrl or Alt from the toolbar goes with the next key typed.
    if ((sticky.ctrl || sticky.alt) && event.key.length === 1 && !altGr) {
      event.preventDefault();
      sendKey(event.key, mods);
      releaseSticky();
      return;
    }
    const plain = !event.ctrlKey && !event.altKey && !event.shiftKey;
    const ctrlOnly = event.ctrlKey && !event.altKey && !event.shiftKey;
    const key = event.key.toLowerCase();
    if (event.key === 'Enter' && !event.shiftKey && !event.ctrlKey && !event.altKey) {
      event.preventDefault();
      submit();
    } else if (event.key === 'Escape' && plain) {
      event.preventDefault();
      sentAhead = '';
      sendKey('Escape', {});
    } else if (ctrlOnly && key === 'c') {
      // Copies when something is selected; otherwise it is Control-C.
      if (field.selectionStart === field.selectionEnd) {
        event.preventDefault();
        sendKey('c', { ctrl: true });
      }
    } else if (ctrlOnly && (key === 'd' || key === 'l')) {
      event.preventDefault();
      sendKey(key, { ctrl: true });
    } else if (ctrlOnly && key === 'z' && field.value === '') {
      event.preventDefault();
      sendKey('z', { ctrl: true });
    } else if ((event.key === 'ArrowUp' || event.key === 'ArrowDown') && plain && !field.value.includes('\n')) {
      event.preventDefault();
      if (state.running) sendKey(event.key === 'ArrowUp' ? 'Up' : 'Down', {});
      else recall(event.key === 'ArrowUp');
    } else if (event.key === 'Backspace' && plain && field.value === '' && sentAhead && state.keys) {
      event.preventDefault();
      takeBack();
    }
  });

  field.addEventListener('beforeinput', (event) => {
    if (direct() || event.inputType !== 'insertText' || !event.data) return;
    // A sticky Ctrl or Alt goes with a character from a phone keyboard too, which has no key
    // event to catch.
    if ((sticky.ctrl || sticky.alt) && event.data.length === 1) {
      event.preventDefault();
      sendKey(event.data, { ctrl: sticky.ctrl, alt: sticky.alt });
      releaseSticky();
      return;
    }
    // A digit typed on an empty line goes straight to a program reading single keys (a
    // "press 1 to 5" menu), which would otherwise wait for an Enter it never asked for.
    if (field.value === '' && state.keys && /^[0-9]$/.test(event.data)) {
      event.preventDefault();
      sendAhead(event.data);
    }
  });

  // In direct mode the field is only a way in: what arrives goes on, and it empties. While a
  // phone keyboard is composing a word nothing is sent, or each step would be sent again.
  function sendDirect() {
    const text = field.value;
    field.value = '';
    if (!text) return;
    if ((sticky.ctrl || sticky.alt) && text.length === 1) {
      sendKey(text, { ctrl: sticky.ctrl, alt: sticky.alt });
      releaseSticky();
    } else {
      sendText(text.replace(/\n/g, '\r'));
    }
  }

  field.addEventListener('compositionend', () => {
    if (direct()) sendDirect();
  });

  field.addEventListener('input', (event) => {
    if (direct()) {
      if (event.isComposing || event.inputType === 'insertCompositionText') return;
      if (event.inputType === 'insertLineBreak') { field.value = ''; sendKey('Enter', {}); return; }
      sendDirect();
      return;
    }
    // Some phone keyboards cannot have their input stopped: the digit is taken back out.
    if (state.keys && /^[0-9]$/.test(field.value) && event.inputType === 'insertText' && !event.isComposing) {
      const digit = field.value;
      field.value = '';
      sendAhead(digit);
    }
    if (field.value === '') historyIndex = null;
  });

  field.addEventListener('paste', (event) => {
    if (!direct()) return; // Pastes into the field, to look at before sending.
    event.preventDefault();
    const text = (event.clipboardData || window.clipboardData).getData('text');
    if (text && watching !== null) {
      send({ t: 'paste', tab: watching, text });
      announce(`Pasted ${text.length} characters to the program.`);
    }
  });

  // -- The Keys toolbar: one Tab stop, arrows move along it ----------------------------------

  const toolbarButtons = Array.from(keysBar.querySelectorAll('button'));
  toolbarButtons.forEach((button, i) => { button.tabIndex = i === 0 ? 0 : -1; });

  function moveInToolbar(to) {
    const index = (to + toolbarButtons.length) % toolbarButtons.length;
    toolbarButtons.forEach((button, i) => { button.tabIndex = i === index ? 0 : -1; });
    toolbarButtons[index].focus();
  }

  keysBar.addEventListener('keydown', (event) => {
    const current = toolbarButtons.indexOf(document.activeElement);
    if (current < 0) return;
    if (event.key === 'ArrowRight' || event.key === 'ArrowDown') { event.preventDefault(); moveInToolbar(current + 1); }
    else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') { event.preventDefault(); moveInToolbar(current - 1); }
    else if (event.key === 'Home') { event.preventDefault(); moveInToolbar(0); }
    else if (event.key === 'End') { event.preventDefault(); moveInToolbar(toolbarButtons.length - 1); }
  });

  // A tap on a key keeps the phone keyboard up: the field keeps focus.
  keysBar.addEventListener('pointerdown', (event) => {
    if (event.pointerType === 'touch' && document.activeElement === field && event.target.closest('button')) {
      event.preventDefault();
    }
  });

  keysBar.addEventListener('click', (event) => {
    const button = event.target.closest('button');
    if (!button) return;
    toolbarButtons.forEach((b) => { b.tabIndex = b === button ? 0 : -1; });
    const modifier = button.dataset.modifier;
    if (modifier) {
      sticky[modifier] = !sticky[modifier];
      button.setAttribute('aria-pressed', String(sticky[modifier]));
      return;
    }
    if (button.dataset.key === 'Backspace' && field.value === '' && sentAhead && state.keys) {
      takeBack();
      return;
    }
    const mods = {
      ctrl: button.dataset.ctrl === '1' || sticky.ctrl,
      alt: sticky.alt,
      shift: button.dataset.shift === '1',
    };
    sendKey(button.dataset.key, mods);
    releaseSticky();
  });

  $('new-tab').addEventListener('click', () => {
    if (send({ t: 'newtab' })) announce('New tab asked for. It appears in the list of terminals.');
  });

  updateFieldMode();
  connect();
})();

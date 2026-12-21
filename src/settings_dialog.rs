//! File > Settings: every remembered setting, in tabs. Ctrl+Tab and Ctrl+Shift+Tab move between
//! the tabs, and each tab is an ordinary set of labelled controls.
//!
//! - General: the shell, where new tabs start, the command line, the bell's sound, colours, clearing the transcript,
//!   menus in programs.
//! - Full-Screen Programs: how vim, less and the like are spoken.
//! - Output Review: what becomes a heading on the review page, and what is left out.
//! - Review Keywords: the keywords that turn lines into headings.
//! - Key Bindings: the key for every command.
//! - Remote: remote access from a browser -- on or off, who may sign in, which network
//!   adapters it listens on, and its certificate.
//!
//! Nothing is saved until OK.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use wxdragon::prelude::*;

use crate::keymap::{self, Parts};
use crate::narrator::Indentation;
use crate::review::{self, Keyword, MatchType};
use crate::settings::{self, NewTabFolder};
use crate::shell;
use crate::sounds;

pub const REPEAT_CHOICES: [usize; 8] = [0, 3, 4, 5, 6, 8, 10, 16];

/// What changed, for what the windows have to redo.
pub struct Changes {
    pub track_cursor: bool,
    pub keys: bool,
}

/// A label and its control side by side. The label must be created just before the control,
/// so screen readers take it for the control's name.
fn row<W: WxWidget>(sizer: &BoxSizer, label: &StaticText, control: &W) {
    let row = BoxSizer::builder(Orientation::Horizontal).build();
    row.add(label, 0, SizerFlag::AlignCenterVertical | SizerFlag::Right, 6);
    row.add(control, 0, SizerFlag::AlignCenterVertical, 0);
    sizer.add_sizer(&row, 0, SizerFlag::All, 6);
}

fn page(notebook: &Notebook) -> (Panel, BoxSizer) {
    let panel = Panel::builder(notebook).build();
    let sizer = BoxSizer::builder(Orientation::Vertical).build();
    (panel, sizer)
}

fn finish(notebook: &Notebook, panel: &Panel, sizer: BoxSizer, title: &str) {
    // The page is named after its tab, for screen readers that name the page they are in.
    panel.set_label(title);
    panel.set_sizer(sizer, true);
    notebook.add_page(panel, title, false, None);
}

fn warn(parent: &dyn WxWidget, message: &str, title: &str) {
    MessageDialog::builder(parent, message, title)
        .with_style(MessageDialogStyle::OK | MessageDialogStyle::IconWarning)
        .build()
        .show_modal();
}

fn level_choices() -> Vec<String> {
    std::iter::once("Off".to_string()).chain((1..=6).map(|n| format!("Level {n}"))).collect()
}

pub fn run(parent: &Frame) -> Option<Changes> {
    let s = settings::get();
    let dialog = Dialog::builder(parent, "Settings").build();
    let outer = BoxSizer::builder(Orientation::Vertical).build();
    let notebook = Notebook::builder(&dialog).build();

    // -- General ------------------------------------------------------------------------
    let (general, sizer) = page(&notebook);
    let shells = shell::available_shells();
    let current_shell = if s.shell.is_empty() { shells.first().map(|s| s.0).unwrap_or("") } else { s.shell.as_str() };
    let shell_label = StaticText::builder(&general).with_label("Sh&ell for new tabs:").build();
    let shell_choice = Choice::builder(&general)
        .with_choices(shells.iter().map(|(_, label)| label.to_string()).collect())
        .with_selection(Some(shells.iter().position(|(value, _)| *value == current_shell).unwrap_or(0) as u32))
        .build();
    row(&sizer, &shell_label, &shell_choice);
    // Where new tabs and windows start. The folder field is only for "This folder", and is
    // disabled (out of the Tab order) otherwise.
    let folder_label = StaticText::builder(&general).with_label("&New tabs and windows start in:").build();
    let folder_choice = Choice::builder(&general)
        .with_choices(vec!["Your home folder".into(), "The folder of the tab they are opened from".into(), "This folder:".into()])
        .with_selection(Some(match s.new_tab_folder {
            NewTabFolder::Home => 0,
            NewTabFolder::Current => 1,
            NewTabFolder::Custom => 2,
        }))
        .build();
    row(&sizer, &folder_label, &folder_choice);
    let custom_label = StaticText::builder(&general).with_label("&Folder:").build();
    let custom_folder = TextCtrl::builder(&general).with_value(&s.new_tab_custom_folder).with_size(Size::new(360, -1)).build();
    let browse = Button::builder(&general).with_label("Br&owse...").build();
    {
        let custom_row = BoxSizer::builder(Orientation::Horizontal).build();
        custom_row.add(&custom_label, 0, SizerFlag::AlignCenterVertical | SizerFlag::Right, 6);
        custom_row.add(&custom_folder, 0, SizerFlag::AlignCenterVertical | SizerFlag::Right, 6);
        custom_row.add(&browse, 0, SizerFlag::AlignCenterVertical, 0);
        sizer.add_sizer(&custom_row, 0, SizerFlag::All, 6);
    }
    let enable_custom = move |on: bool| {
        custom_label.enable(on);
        custom_folder.enable(on);
        browse.enable(on);
    };
    enable_custom(s.new_tab_folder == NewTabFolder::Custom);
    folder_choice.on_selection_changed(move |event| enable_custom(event.get_selection() == Some(2)));
    {
        let dialog = dialog;
        browse.on_click(move |_| {
            let start = custom_folder.get_value();
            let start = if start.trim().is_empty() { shell::home_dir().display().to_string() } else { start };
            let picker = DirDialog::builder(&dialog, "Folder new tabs and windows start in", &start)
                .with_style(DirDialogStyle::Default.bits() | DirDialogStyle::MustExist.bits())
                .build();
            if picker.show_modal() == ID_OK {
                if let Some(path) = picker.get_path() {
                    custom_folder.set_value(&path);
                }
            }
            custom_folder.set_focus();
        });
    }
    // The bell: the Windows beep, nothing, or a sound from the sounds folder. Each plays as
    // it is selected, so arrowing through the list is hearing them.
    let mut bell_values = vec![sounds::WINDOWS_BEEP.to_string(), sounds::NONE.to_string()];
    let mut bell_labels = vec![format!("{} beep", crate::platform::SYSTEM_NAME), "None".to_string()];
    for name in sounds::available() {
        bell_labels.push(sounds::label(&name));
        bell_values.push(name);
    }
    if !bell_values.contains(&s.bell_sound) {
        // A sound no longer in the folder stays chosen until another is.
        bell_labels.push(format!("{} (missing)", sounds::label(&s.bell_sound)));
        bell_values.push(s.bell_sound.clone());
    }
    let bell_sound_label = StaticText::builder(&general).with_label("&Bell sound:").build();
    let bell_sound = Choice::builder(&general)
        .with_choices(bell_labels)
        .with_selection(Some(bell_values.iter().position(|v| *v == s.bell_sound).unwrap_or(0) as u32))
        .build();
    row(&sizer, &bell_sound_label, &bell_sound);
    let previews = bell_values.clone();
    bell_sound.on_selection_changed(move |event| {
        if let Some(value) = event.get_selection().and_then(|i| previews.get(i as usize)) {
            sounds::play(value);
        }
    });
    let vi = CheckBox::builder(&general).with_label("&Vi-style command line editing").with_value(s.vi_command_line).build();
    sizer.add(&vi, 0, SizerFlag::All, 6);
    let colors = CheckBox::builder(&general).with_label("Announce co&lors in new output").with_value(s.announce_colors).build();
    sizer.add(&colors, 0, SizerFlag::All, 6);
    let track_selection = CheckBox::builder(&general)
        .with_label("Read only the selected &item when moving through a program's menu")
        .with_value(s.track_selection)
        .build();
    sizer.add(&track_selection, 0, SizerFlag::All, 6);
    let speak_prompt = CheckBox::builder(&general)
        .with_label("Speak the &prompt when a command finishes")
        .with_value(s.speak_prompt)
        .build();
    sizer.add(&speak_prompt, 0, SizerFlag::All, 6);
    let add_periods = CheckBox::builder(&general)
        .with_label("&Add a period to spoken lines that do not end in punctuation")
        .with_value(s.add_periods)
        .build();
    sizer.add(&add_periods, 0, SizerFlag::All, 6);
    let auto_clear = CheckBox::builder(&general)
        .with_label("&Trim the oldest output when the transcript gets too long")
        .with_value(s.auto_clear)
        .build();
    sizer.add(&auto_clear, 0, SizerFlag::All, 6);
    let limit_label = StaticText::builder(&general).with_label("Trim when it passes this many c&haracters:").build();
    let limit = SpinCtrl::builder(&general)
        .with_range(1_000, 100_000_000)
        .with_initial_value(s.auto_clear_limit.clamp(1_000, 100_000_000) as i32)
        .with_size(Size::new(160, -1))
        .build();
    row(&sizer, &limit_label, &limit);
    let direct_numbers = CheckBox::builder(&general)
        .with_label("Send n&umber keys straight to programs that read single keys")
        .with_value(s.direct_number_keys)
        .build();
    sizer.add(&direct_numbers, 0, SizerFlag::All, 6);
    finish(&notebook, &general, sizer, "General");

    // -- Full-screen programs ------------------------------------------------------------
    let (full_screen, sizer) = page(&notebook);
    let track_cursor = CheckBox::builder(&full_screen).with_label("&Track the cursor").with_value(s.track_cursor).build();
    sizer.add(&track_cursor, 0, SizerFlag::All, 6);
    let symbols = CheckBox::builder(&full_screen)
        .with_label("Process &symbols inside AccessTerm (on: \"?\" is said as \"question mark\"; off: it goes to the screen reader as \"?\")")
        .with_value(s.speak_symbols)
        .build();
    sizer.add(&symbols, 0, SizerFlag::All, 6);
    let bell = CheckBox::builder(&full_screen).with_label("Speak the &bell").with_value(s.speak_bell_in_full_screen).build();
    sizer.add(&bell, 0, SizerFlag::All, 6);
    let indentation_label = StaticText::builder(&full_screen).with_label("In&dentation:").build();
    let indentation = Choice::builder(&full_screen)
        .with_choices(vec!["Not announced".into(), "Tones".into(), "Spoken".into()])
        .with_selection(Some(match s.indentation {
            Indentation::Off => 0,
            Indentation::Tones => 1,
            Indentation::Spoken => 2,
        }))
        .build();
    row(&sizer, &indentation_label, &indentation);
    let repeats_label = StaticText::builder(&full_screen).with_label("Count &repeated symbols:").build();
    let repeats = Choice::builder(&full_screen)
        .with_choices(REPEAT_CHOICES.iter().map(|&n| if n == 0 { "Off".to_string() } else { format!("From {n} in a row") }).collect())
        .with_selection(Some(REPEAT_CHOICES.iter().position(|&n| n == s.repeat_threshold).unwrap_or(2) as u32))
        .build();
    row(&sizer, &repeats_label, &repeats);
    finish(&notebook, &full_screen, sizer, "Full-Screen Programs");

    // -- Output review -------------------------------------------------------------------
    let (output, sizer) = page(&notebook);
    let command_label = StaticText::builder(&output).with_label("&Commands you ran are headings of:").build();
    let command_level = Choice::builder(&output)
        .with_choices(level_choices())
        .with_selection(Some(s.review_command_level.min(6) as u32))
        .build();
    row(&sizer, &command_label, &command_level);
    let turn_label = StaticText::builder(&output).with_label("&Turns inside a command (Claude Code questions) are headings of:").build();
    let turn_level = Choice::builder(&output).with_choices(level_choices()).with_selection(Some(s.review_turn_level.min(6) as u32)).build();
    row(&sizer, &turn_label, &turn_level);
    let mark_sections = CheckBox::builder(&output)
        .with_label("&Mark where each command and turn starts and ends")
        .with_value(s.review_mark_sections)
        .build();
    sizer.add(&mark_sections, 0, SizerFlag::All, 6);
    let separate_colors = CheckBox::builder(&output)
        .with_label("Put a &separator before each color change")
        .with_value(s.review_separate_colors)
        .build();
    sizer.add(&separate_colors, 0, SizerFlag::All, 6);
    let note = StaticText::builder(&output).with_label("Lines that match a keyword are headings too: see Review Keywords.").build();
    sizer.add(&note, 0, SizerFlag::All, 6);
    let strip_drawing = CheckBox::builder(&output)
        .with_label("Remove line dra&wing and progress bars")
        .with_value(s.review_strip_drawing)
        .build();
    sizer.add(&strip_drawing, 0, SizerFlag::All, 6);
    let strip_timestamps = CheckBox::builder(&output)
        .with_label("Remove &dates and times")
        .with_value(s.review_strip_timestamps)
        .build();
    sizer.add(&strip_timestamps, 0, SizerFlag::All, 6);
    let blank_lines = CheckBox::builder(&output).with_label("&Keep blank lines").with_value(s.review_keep_blank_lines).build();
    sizer.add(&blank_lines, 0, SizerFlag::All, 6);
    let line_numbers = CheckBox::builder(&output)
        .with_label("Show line &numbers")
        .with_value(s.review_show_line_numbers)
        .build();
    sizer.add(&line_numbers, 0, SizerFlag::All, 6);
    let max_lines_label = StaticText::builder(&output).with_label("Keep only the most recent &lines (0 for all):").build();
    let max_lines = SpinCtrl::builder(&output)
        .with_range(0, 100_000)
        .with_initial_value(s.review_max_lines.min(100_000) as i32)
        .with_size(Size::new(120, -1))
        .build();
    row(&sizer, &max_lines_label, &max_lines);
    finish(&notebook, &output, sizer, "Output Review");

    // -- Review keywords -----------------------------------------------------------------
    let (keywords_page, sizer) = page(&notebook);
    let keywords = Rc::new(RefCell::new(s.keywords.clone()));
    keywords_tab(&dialog, &keywords_page, &sizer, keywords.clone());
    finish(&notebook, &keywords_page, sizer, "Review Keywords");

    // -- Key bindings --------------------------------------------------------------------
    let (keys_page, sizer) = page(&notebook);
    let bindings: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(keymap::COMMANDS.iter().map(|c| keymap::current(c.name)).collect()));
    keys_tab(&dialog, &keys_page, &sizer, bindings.clone());
    finish(&notebook, &keys_page, sizer, "Key Bindings");

    // -- Remote --------------------------------------------------------------------------
    let (remote_page, sizer) = page(&notebook);
    let remote = remote_tab(&dialog, &remote_page, &sizer, &s.remote);
    finish(&notebook, &remote_page, sizer, "Remote");

    notebook.set_selection(0);
    // Wide enough for every tab to show, so none is behind a scroll arrow.
    notebook.set_min_size(Size::new(800, -1));
    outer.add(&notebook, 1, SizerFlag::Expand | SizerFlag::All, 6);
    let buttons = BoxSizer::builder(Orientation::Horizontal).build();
    let ok = Button::builder(&dialog).with_id(ID_OK).with_label("OK").build();
    let cancel = Button::builder(&dialog).with_id(ID_CANCEL).with_label("Cancel").build();
    buttons.add(&ok, 0, SizerFlag::All, 6);
    buttons.add(&cancel, 0, SizerFlag::All, 6);
    outer.add_sizer(&buttons, 0, SizerFlag::AlignRight | SizerFlag::All, 6);
    ok.set_default();
    dialog.set_sizer_and_fit(outer, true);
    dialog.centre();
    shell_choice.set_focus();

    // OK stays in the dialog while remote access is set up in a way that cannot work.
    let (accepted, remote_settings) = loop {
        crate::platform::name_controls(dialog.get_handle());
        if dialog.show_modal() != ID_OK {
            break (false, None);
        }
        match remote.collect(&dialog, &s.remote) {
            Ok(remote_settings) => break (true, Some(remote_settings)),
            Err(focus) => {
                notebook.set_selection(5);
                focus.set_focus();
            }
        }
    };
    let changes = accepted.then(|| {
        let overrides: BTreeMap<String, String> = keymap::COMMANDS
            .iter()
            .zip(bindings.borrow().iter())
            .filter(|(c, shortcut)| c.default != shortcut.as_str())
            .map(|(c, shortcut)| (c.name.to_string(), shortcut.clone()))
            .collect();
        let changes = Changes {
            track_cursor: track_cursor.get_value() != s.track_cursor,
            keys: overrides != s.key_bindings,
        };
        settings::update(|n| {
            if let Some((value, _)) = shell_choice.get_selection().and_then(|i| shells.get(i as usize)) {
                n.shell = value.to_string();
            }
            n.new_tab_folder = match folder_choice.get_selection() {
                Some(0) => NewTabFolder::Home,
                Some(2) => NewTabFolder::Custom,
                _ => NewTabFolder::Current,
            };
            n.new_tab_custom_folder = custom_folder.get_value().trim().to_string();
            if let Some(value) = bell_sound.get_selection().and_then(|i| bell_values.get(i as usize)) {
                n.bell_sound = value.clone();
            }
            n.vi_command_line = vi.get_value();
            n.announce_colors = colors.get_value();
            n.track_selection = track_selection.get_value();
            n.speak_prompt = speak_prompt.get_value();
            n.add_periods = add_periods.get_value();
            n.auto_clear = auto_clear.get_value();
            n.auto_clear_limit = limit.value().max(1_000) as usize;
            n.direct_number_keys = direct_numbers.get_value();
            if let Some(remote_settings) = remote_settings.clone() {
                n.remote = remote_settings;
            }
            n.track_cursor = track_cursor.get_value();
            n.speak_symbols = symbols.get_value();
            n.speak_bell_in_full_screen = bell.get_value();
            n.indentation = match indentation.get_selection() {
                Some(0) => Indentation::Off,
                Some(1) => Indentation::Tones,
                _ => Indentation::Spoken,
            };
            if let Some(index) = repeats.get_selection() {
                n.repeat_threshold = REPEAT_CHOICES[(index as usize).min(REPEAT_CHOICES.len() - 1)];
            }
            n.review_command_level = command_level.get_selection().unwrap_or(1).min(6) as u8;
            n.review_turn_level = turn_level.get_selection().unwrap_or(1).min(6) as u8;
            n.review_mark_sections = mark_sections.get_value();
            n.review_separate_colors = separate_colors.get_value();
            n.review_strip_drawing = strip_drawing.get_value();
            n.review_keep_blank_lines = blank_lines.get_value();
            n.review_strip_timestamps = strip_timestamps.get_value();
            n.review_show_line_numbers = line_numbers.get_value();
            n.review_max_lines = max_lines.value().max(0) as usize;
            n.keywords = keywords.borrow().clone();
            n.key_bindings = overrides;
        });
        changes
    });
    dialog.destroy();
    changes
}

// -- Review keywords tab ----------------------------------------------------------------------

fn keywords_tab(dialog: &Dialog, panel: &Panel, sizer: &BoxSizer, keywords: Rc<RefCell<Vec<Keyword>>>) {
    let dialog = *dialog;
    let intro = StaticText::builder(panel)
        .with_label("Lines a keyword matches become headings in the output review. Matching ignores case.")
        .build();
    sizer.add(&intro, 0, SizerFlag::All, 6);
    let list_label = StaticText::builder(panel).with_label("&Keywords:").build();
    let list = ListBox::builder(panel).with_size(Size::new(520, 220)).build();
    sizer.add(&list_label, 0, SizerFlag::Left | SizerFlag::Right | SizerFlag::Top, 6);
    sizer.add(&list, 1, SizerFlag::Expand | SizerFlag::All, 6);

    let fill = move |list: &ListBox, keywords: &[Keyword], select: Option<usize>| {
        list.clear();
        for keyword in keywords {
            list.append(&keyword.describe());
        }
        if let Some(index) = select.filter(|&i| i < keywords.len()) {
            list.set_selection(index as u32, true);
        }
    };
    fill(&list, &keywords.borrow(), Some(0));

    let buttons = BoxSizer::builder(Orientation::Horizontal).build();
    let add = Button::builder(panel).with_label("&Add...").build();
    let edit = Button::builder(panel).with_label("&Edit...").build();
    let remove = Button::builder(panel).with_label("&Remove").build();
    let import = Button::builder(panel).with_label("&Import...").build();
    let export = Button::builder(panel).with_label("Ex&port...").build();
    for button in [&add, &edit, &remove, &import, &export] {
        buttons.add(button, 0, SizerFlag::All, 6);
    }
    sizer.add_sizer(&buttons, 0, SizerFlag::All, 0);

    {
        let keywords = keywords.clone();
        import.on_click(move |_| {
            if let Some((imported, replace)) = import_keywords(&dialog) {
                let summary = if replace {
                    *keywords.borrow_mut() = imported.clone();
                    format!("Replaced with {} keywords", imported.len())
                } else {
                    let (added, changed) = review::merge_keywords(&mut keywords.borrow_mut(), &imported);
                    format!("Added {added}, changed {changed}")
                };
                fill(&list, &keywords.borrow(), Some(0));
                crate::speech::speak(&format!("{summary}. OK keeps them."), true);
            }
            list.set_focus();
        });
    }
    {
        let keywords = keywords.clone();
        export.on_click(move |_| {
            let file = FileDialog::builder(&dialog)
                .with_message("Export keywords")
                .with_default_file("accessterm-keywords.json")
                .with_wildcard("Keyword files (*.json)|*.json|All files (*.*)|*.*")
                .with_style(FileDialogStyle::Save | FileDialogStyle::OverwritePrompt)
                .build();
            if file.show_modal() == ID_OK {
                if let Some(path) = file.get_path() {
                    match std::fs::write(&path, review::export_keywords(&keywords.borrow())) {
                        Ok(()) => crate::speech::speak(&format!("Exported {} keywords", keywords.borrow().len()), true),
                        Err(e) => warn(&dialog, &format!("Could not write {path}:\n{e}"), "Export Keywords"),
                    }
                }
            }
            list.set_focus();
        });
    }

    {
        let keywords = keywords.clone();
        add.on_click(move |_| {
            if let Some(keyword) = keyword_editor(&dialog, &Keyword::default(), "Add Keyword") {
                keywords.borrow_mut().push(keyword);
                let count = keywords.borrow().len();
                fill(&list, &keywords.borrow(), Some(count - 1));
            }
            list.set_focus();
        });
    }
    let edit_selected = {
        let keywords = keywords.clone();
        move || {
            let Some(index) = list.get_selection().map(|i| i as usize) else { return };
            let Some(current) = keywords.borrow().get(index).cloned() else { return };
            if let Some(keyword) = keyword_editor(&dialog, &current, "Edit Keyword") {
                keywords.borrow_mut()[index] = keyword;
                fill(&list, &keywords.borrow(), Some(index));
            }
            list.set_focus();
        }
    };
    {
        let edit_selected = edit_selected.clone();
        edit.on_click(move |_| edit_selected());
    }
    list.on_item_double_clicked(move |_| edit_selected());
    {
        let keywords = keywords.clone();
        remove.on_click(move |_| {
            let Some(index) = list.get_selection().map(|i| i as usize) else { return };
            if index < keywords.borrow().len() {
                keywords.borrow_mut().remove(index);
                let count = keywords.borrow().len();
                fill(&list, &keywords.borrow(), if count == 0 { None } else { Some(index.min(count - 1)) });
            }
            list.set_focus();
        });
    }
}

/// Asks for a keyword file (Termview's, from NVDA's settings folder, if there is one), reads
/// it, and asks whether to add its keywords or replace the list with them. Some((keywords,
/// replace)) to go ahead.
fn import_keywords(parent: &Dialog) -> Option<(Vec<Keyword>, bool)> {
    let nvda = std::env::var_os("APPDATA").map(|a| std::path::PathBuf::from(a).join("nvda"));
    let termview = nvda.as_ref().map(|d| d.join("termview-keywords.json")).filter(|f| f.exists());
    let mut builder = FileDialog::builder(parent)
        .with_message("Import keywords from Termview or AccessTerm")
        .with_wildcard("Keyword files (*.json)|*.json|All files (*.*)|*.*")
        .with_style(FileDialogStyle::Open | FileDialogStyle::FileMustExist);
    let dir = nvda.filter(|d| d.is_dir()).map(|d| d.display().to_string());
    if let Some(dir) = &dir {
        builder = builder.with_default_dir(dir);
    }
    if termview.is_some() {
        builder = builder.with_default_file("termview-keywords.json");
    }
    let file = builder.build();
    if file.show_modal() != ID_OK {
        return None;
    }
    let path = file.get_path()?;
    let imported = match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| review::parse_keywords(&t)) {
        Ok(imported) => imported,
        Err(e) => {
            warn(parent, &format!("Could not import {path}:\n{e}"), "Import Keywords");
            return None;
        }
    };
    let mut message = if imported.keywords.is_empty() {
        "There are no keywords in this file that AccessTerm can use.".to_string()
    } else {
        let names: Vec<&str> = imported.keywords.iter().map(|k| k.pattern.as_str()).collect();
        format!("{} keywords: {}.", imported.keywords.len(), names.join(", "))
    };
    if !imported.skipped.is_empty() {
        message.push_str(&format!(
            "\n\nLeft out, because a regular expression here cannot use them:\n{}",
            imported.skipped.join("\n")
        ));
    }
    if imported.keywords.is_empty() {
        warn(parent, &message, "Import Keywords");
        return None;
    }
    message.push_str("\n\nAdd them to your keywords (one you already have takes the imported level), or replace your keywords with them?");
    let ask = MessageDialog::builder(parent, &message, "Import Keywords")
        .with_style(MessageDialogStyle::YesNo | MessageDialogStyle::Cancel | MessageDialogStyle::IconQuestion)
        .build();
    ask.set_yes_no_labels("&Add", "&Replace");
    match ask.show_modal() {
        r if r == ID_YES => Some((imported.keywords, false)),
        r if r == ID_NO => Some((imported.keywords, true)),
        _ => None,
    }
}

/// One keyword, edited. A regular expression that does not compile is refused, with why.
fn keyword_editor(parent: &Dialog, keyword: &Keyword, title: &str) -> Option<Keyword> {
    let dialog = Dialog::builder(parent, title).build();
    let sizer = BoxSizer::builder(Orientation::Vertical).build();
    let pattern_label = StaticText::builder(&dialog).with_label("&Keyword:").build();
    let pattern = TextCtrl::builder(&dialog).with_value(&keyword.pattern).with_size(Size::new(300, -1)).build();
    row(&sizer, &pattern_label, &pattern);
    let match_label = StaticText::builder(&dialog).with_label("&Match:").build();
    let kinds: Vec<String> = MatchType::ALL.iter().map(|m| m.label().to_string()).collect();
    let kind_index = MatchType::ALL.iter().position(|&m| m == keyword.match_type).unwrap_or(0) as u32;
    let kind = Choice::builder(&dialog).with_choices(kinds).with_selection(Some(kind_index)).build();
    row(&sizer, &match_label, &kind);
    let level_label = StaticText::builder(&dialog).with_label("Heading &level:").build();
    let level = SpinCtrl::builder(&dialog)
        .with_range(review::MIN_LEVEL as i32, review::MAX_LEVEL as i32)
        .with_initial_value(keyword.level as i32)
        .build();
    row(&sizer, &level_label, &level);
    let enabled = CheckBox::builder(&dialog).with_label("&Enabled").with_value(keyword.enabled).build();
    sizer.add(&enabled, 0, SizerFlag::All, 6);
    let buttons = BoxSizer::builder(Orientation::Horizontal).build();
    let ok = Button::builder(&dialog).with_id(ID_OK).with_label("OK").build();
    let cancel = Button::builder(&dialog).with_id(ID_CANCEL).with_label("Cancel").build();
    buttons.add(&ok, 0, SizerFlag::All, 6);
    buttons.add(&cancel, 0, SizerFlag::All, 6);
    sizer.add_sizer(&buttons, 0, SizerFlag::AlignRight | SizerFlag::All, 6);
    ok.set_default();
    dialog.set_sizer_and_fit(sizer, true);
    dialog.centre();
    pattern.set_focus();

    let result = loop {
        crate::platform::name_controls(dialog.get_handle());
        if dialog.show_modal() != ID_OK {
            break None;
        }
        let candidate = Keyword {
            pattern: pattern.get_value(),
            match_type: MatchType::ALL[(kind.get_selection().unwrap_or(0) as usize).min(MatchType::ALL.len() - 1)],
            level: level.value().clamp(review::MIN_LEVEL as i32, review::MAX_LEVEL as i32) as u8,
            enabled: enabled.get_value(),
        };
        let problem = if candidate.pattern.trim().is_empty() {
            Some("Type the text to look for.".to_string())
        } else {
            candidate.compile().err().map(|e| format!("That regular expression does not work:\n{e}"))
        };
        match problem {
            None => break Some(candidate),
            Some(message) => {
                warn(&dialog, &message, title);
                pattern.set_focus();
            }
        }
    };
    dialog.destroy();
    result
}

// -- Key bindings tab -------------------------------------------------------------------------

fn binding_text(index: usize, shortcut: &str) -> String {
    format!("{}: {}", keymap::COMMANDS[index].label, Parts::parse(shortcut).describe())
}

fn keys_tab(dialog: &Dialog, panel: &Panel, sizer: &BoxSizer, bindings: Rc<RefCell<Vec<String>>>) {
    let dialog = *dialog;
    let intro = StaticText::builder(panel)
        .with_label("The key for each command. Select a command, then Change to give it another key.")
        .build();
    sizer.add(&intro, 0, SizerFlag::All, 6);
    let list_label = StaticText::builder(panel).with_label("Co&mmands:").build();
    let list = ListBox::builder(panel).with_size(Size::new(520, 300)).build();
    sizer.add(&list_label, 0, SizerFlag::Left | SizerFlag::Right | SizerFlag::Top, 6);
    sizer.add(&list, 1, SizerFlag::Expand | SizerFlag::All, 6);
    for (index, shortcut) in bindings.borrow().iter().enumerate() {
        list.append(&binding_text(index, shortcut));
    }
    list.set_selection(0, true);

    let buttons = BoxSizer::builder(Orientation::Horizontal).build();
    let change = Button::builder(panel).with_label("&Change...").build();
    let remove = Button::builder(panel).with_label("&Remove key").build();
    let reset = Button::builder(panel).with_label("Reset to &default").build();
    let reset_all = Button::builder(panel).with_label("Reset &all").build();
    for button in [&change, &remove, &reset, &reset_all] {
        buttons.add(button, 0, SizerFlag::All, 6);
    }
    sizer.add_sizer(&buttons, 0, SizerFlag::All, 0);

    // Gives the command a key, taking it from any other command that had it, after asking.
    let assign = {
        let bindings = bindings.clone();
        move |index: usize, shortcut: String| -> bool {
            let canonical = Parts::parse(&shortcut).format();
            if !canonical.is_empty() {
                let other = bindings
                    .borrow()
                    .iter()
                    .enumerate()
                    .position(|(i, s)| i != index && Parts::parse(s).format().eq_ignore_ascii_case(&canonical));
                if let Some(other) = other {
                    let message = format!(
                        "{} is already the key for {}. Use it for {} instead? {} will have no key.",
                        Parts::parse(&canonical).describe(),
                        keymap::COMMANDS[other].label,
                        keymap::COMMANDS[index].label,
                        keymap::COMMANDS[other].label,
                    );
                    let ask = MessageDialog::builder(&dialog, &message, "Key Bindings")
                        .with_style(MessageDialogStyle::YesNo | MessageDialogStyle::IconQuestion)
                        .build();
                    if ask.show_modal() != ID_YES {
                        return false;
                    }
                    bindings.borrow_mut()[other] = String::new();
                    list.set_string(other as u32, &binding_text(other, ""));
                }
            }
            bindings.borrow_mut()[index] = canonical.clone();
            list.set_string(index as u32, &binding_text(index, &canonical));
            true
        }
    };

    let change_selected = {
        let bindings = bindings.clone();
        let assign = assign.clone();
        move || {
            let Some(index) = list.get_selection().map(|i| i as usize) else { return };
            let current = bindings.borrow()[index].clone();
            if let Some(shortcut) = shortcut_editor(&dialog, keymap::COMMANDS[index].label, &current) {
                assign(index, shortcut);
            }
            list.set_focus();
        }
    };
    {
        let change_selected = change_selected.clone();
        change.on_click(move |_| change_selected());
    }
    list.on_item_double_clicked(move |_| change_selected());
    {
        let assign = assign.clone();
        remove.on_click(move |_| {
            if let Some(index) = list.get_selection().map(|i| i as usize) {
                assign(index, String::new());
            }
            list.set_focus();
        });
    }
    reset.on_click(move |_| {
        if let Some(index) = list.get_selection().map(|i| i as usize) {
            assign(index, keymap::COMMANDS[index].default.to_string());
        }
        list.set_focus();
    });
    reset_all.on_click(move |_| {
        let mut all = bindings.borrow_mut();
        for (index, command) in keymap::COMMANDS.iter().enumerate() {
            all[index] = command.default.to_string();
            list.set_string(index as u32, &binding_text(index, command.default));
        }
        list.set_focus();
    });
}

/// The key for one command, chosen as modifiers and a key: no key has to be pressed, so
/// nothing the screen reader or the system catches first gets in the way. Some("") is no key.
fn shortcut_editor(parent: &Dialog, command: &str, current: &str) -> Option<String> {
    let parts = Parts::parse(current);
    let keys = keymap::keys();
    let dialog = Dialog::builder(parent, &format!("Key for {command}")).build();
    let sizer = BoxSizer::builder(Orientation::Vertical).build();
    let intro = StaticText::builder(&dialog).with_label(&format!("Now: {}", parts.describe())).build();
    sizer.add(&intro, 0, SizerFlag::All, 6);
    let mac = cfg!(target_os = "macos");
    let ctrl = CheckBox::builder(&dialog).with_label(if mac { "Command" } else { "C&trl" }).with_value(parts.ctrl).build();
    let control = mac.then(|| CheckBox::builder(&dialog).with_label("Control").with_value(parts.control).build());
    let alt = CheckBox::builder(&dialog).with_label(if mac { "Option" } else { "&Alt" }).with_value(parts.alt).build();
    let shift = CheckBox::builder(&dialog).with_label("&Shift").with_value(parts.shift).build();
    for check in [Some(&ctrl), control.as_ref(), Some(&alt), Some(&shift)].into_iter().flatten() {
        sizer.add(check, 0, SizerFlag::All, 6);
    }
    let key_label = StaticText::builder(&dialog).with_label("&Key:").build();
    let choices: Vec<String> = std::iter::once("None".to_string()).chain(keys.iter().map(|(_, name)| name.clone())).collect();
    let selected = keys.iter().position(|(token, _)| *token == parts.key).map(|i| i + 1).unwrap_or(0) as u32;
    let key = Choice::builder(&dialog).with_choices(choices).with_selection(Some(selected)).build();
    row(&sizer, &key_label, &key);
    let buttons = BoxSizer::builder(Orientation::Horizontal).build();
    let ok = Button::builder(&dialog).with_id(ID_OK).with_label("OK").build();
    let cancel = Button::builder(&dialog).with_id(ID_CANCEL).with_label("Cancel").build();
    buttons.add(&ok, 0, SizerFlag::All, 6);
    buttons.add(&cancel, 0, SizerFlag::All, 6);
    sizer.add_sizer(&buttons, 0, SizerFlag::AlignRight | SizerFlag::All, 6);
    ok.set_default();
    dialog.set_sizer_and_fit(sizer, true);
    dialog.centre();
    ctrl.set_focus();

    let result = loop {
        crate::platform::name_controls(dialog.get_handle());
        if dialog.show_modal() != ID_OK {
            break None;
        }
        let index = key.get_selection().unwrap_or(0) as usize;
        let chosen = Parts {
            ctrl: ctrl.get_value(),
            control: control.as_ref().is_some_and(|c| c.get_value()),
            alt: alt.get_value(),
            shift: shift.get_value(),
            key: if index == 0 { String::new() } else { keys[index - 1].0.clone() },
        };
        match chosen.problem() {
            None => break Some(chosen.format()),
            Some(message) => {
                warn(&dialog, message, "Key Bindings");
                ctrl.set_focus();
            }
        }
    };
    dialog.destroy();
    result
}

// -- Remote tab -------------------------------------------------------------------------------

/// The Remote tab's controls, read when OK is pressed.
struct RemoteControls {
    enabled: CheckBox,
    username: TextCtrl,
    password: TextCtrl,
    confirm: TextCtrl,
    port: SpinCtrl,
    /// One check box per adapter: a real check box says whether it is ticked to every screen
    /// reader, which a check list's items do not.
    adapters: Vec<CheckBox>,
    names: Vec<String>,
    /// Tailscale, or this computer only: chosen without being asked about.
    trusted: Vec<bool>,
    cert_file: TextCtrl,
    key_file: TextCtrl,
}

impl RemoteControls {
    /// The settings the tab says, or the control to go back to when they cannot work.
    fn collect(&self, dialog: &Dialog, old: &settings::RemoteSettings) -> Result<settings::RemoteSettings, Box<dyn WxWidget>> {
        let title = "Remote Access";
        let mut new = old.clone();
        new.enabled = self.enabled.get_value();
        new.username = self.username.get_value().trim().to_string();
        new.port = self.port.value().clamp(1, 65_535) as u16;
        new.interfaces = (0..self.names.len()).filter(|&i| self.adapters[i].get_value()).map(|i| self.names[i].clone()).collect();
        // Adapters chosen before that are not here now (unplugged, VPN not running) stay
        // chosen, unless the list was changed.
        for name in &old.interfaces {
            if !self.names.iter().any(|n| n.eq_ignore_ascii_case(name)) && !new.interfaces.contains(name) {
                new.interfaces.push(name.clone());
            }
        }
        new.cert_file = self.cert_file.get_value().trim().to_string();
        new.key_file = self.key_file.get_value().trim().to_string();
        let password = self.password.get_value();
        let confirm = self.confirm.get_value();
        if !password.is_empty() || !confirm.is_empty() {
            if password != confirm {
                warn(dialog, "The two passwords are not the same. Type the new password again in both fields.", title);
                return Err(Box::new(self.password));
            }
            if password.chars().count() < crate::remote::auth::MIN_PASSWORD {
                let message = format!(
                    "The password needs at least {} characters. Whoever has it has a shell on this computer.",
                    crate::remote::auth::MIN_PASSWORD
                );
                warn(dialog, &message, title);
                return Err(Box::new(self.password));
            }
            match crate::remote::auth::hash_password(&password) {
                Ok(hash) => new.password_hash = hash,
                Err(e) => {
                    warn(dialog, &format!("The password could not be stored: {e}"), title);
                    return Err(Box::new(self.password));
                }
            }
        }
        if (new.cert_file.is_empty()) != (new.key_file.is_empty()) {
            warn(dialog, "A certificate of your own needs both its certificate file and its key file. Leave both blank to use AccessTerm's own.", title);
            return Err(Box::new(if new.cert_file.is_empty() { self.cert_file } else { self.key_file }));
        }
        if !new.enabled {
            return Ok(new);
        }
        if new.username.is_empty() {
            warn(dialog, "Remote access needs a user name.", title);
            return Err(Box::new(self.username));
        }
        if new.password_hash.is_empty() {
            warn(dialog, "Remote access needs a password. Type it in both password fields.", title);
            return Err(Box::new(self.password));
        }
        if new.interfaces.is_empty() {
            warn(dialog, "Choose at least one network adapter to listen on, such as Tailscale.", title);
            return Err(match self.adapters.first() {
                Some(first) => Box::new(*first),
                None => Box::new(self.port),
            });
        }
        if new.port < 1024 {
            warn(dialog, "Choose a port from 1024 up.", title);
            return Err(Box::new(self.port));
        }
        // Listening anywhere but Tailscale is asked about each time it is newly chosen.
        let open: Vec<usize> = (0..self.names.len())
            .filter(|&i| self.adapters[i].get_value() && !self.trusted[i])
            .filter(|&i| !old.enabled || !old.interfaces.contains(&self.names[i]))
            .collect();
        if !open.is_empty() {
            let names: Vec<&str> = open.iter().map(|&i| self.names[i].as_str()).collect();
            let one = names.len() == 1;
            let message = format!(
                "{} {} not Tailscale. Anyone who can reach {} -- everyone on that network, or on a company VPN, everyone in the company -- \
                 can reach the sign-in page, and with the password, a shell on this computer. (Public IPv6 addresses are left out, so \
                 the internet at large cannot.) Listen on {} anyway?",
                names.join(", "),
                if one { "is" } else { "are" },
                if one { "it" } else { "them" },
                if one { "it" } else { "them" },
            );
            let ask = MessageDialog::builder(dialog, &message, title)
                .with_style(MessageDialogStyle::YesNo | MessageDialogStyle::NoDefault | MessageDialogStyle::IconWarning)
                .build();
            if ask.show_modal() != ID_YES {
                return Err(Box::new(self.adapters[open[0]]));
            }
        }
        Ok(new)
    }
}

fn remote_tab(dialog: &Dialog, panel: &Panel, sizer: &BoxSizer, s: &settings::RemoteSettings) -> RemoteControls {
    let dialog = *dialog;
    let warning = StaticText::builder(panel)
        .with_label(
            "Remote access lets a browser on another computer or a phone use every terminal here, \
             reading and typing. Whoever signs in can run anything as you. Listen only on a VPN such as \
             Tailscale, and use a long password.",
        )
        .build();
    warning.wrap(740);
    sizer.add(&warning, 0, SizerFlag::All, 6);
    let enabled = CheckBox::builder(panel).with_label("&Enable remote access").with_value(s.enabled).build();
    sizer.add(&enabled, 0, SizerFlag::All, 6);
    // Moving into the tab does not read the warning above; ticking the box does.
    enabled.on_toggled(move |event| {
        if event.is_checked() {
            crate::speech::speak(
                "Whoever signs in can run anything as you. Listen only on a VPN such as Tailscale, and use a long password.",
                false,
            );
        }
    });

    let username_label = StaticText::builder(panel).with_label("&User name:").build();
    let username = TextCtrl::builder(panel).with_value(&s.username).with_size(Size::new(260, -1)).build();
    row(sizer, &username_label, &username);
    let password_text = if s.password_hash.is_empty() {
        "Pass&word:".to_string()
    } else {
        "New pass&word (blank keeps the current one):".to_string()
    };
    let password_label = StaticText::builder(panel).with_label(&password_text).build();
    let password = TextCtrl::builder(panel).with_style(TextCtrlStyle::Password).with_size(Size::new(260, -1)).build();
    row(sizer, &password_label, &password);
    let confirm_label = StaticText::builder(panel).with_label("&Confirm password:").build();
    let confirm = TextCtrl::builder(panel).with_style(TextCtrlStyle::Password).with_size(Size::new(260, -1)).build();
    row(sizer, &confirm_label, &confirm);
    let port_label = StaticText::builder(panel).with_label("&Port:").build();
    let port = SpinCtrl::builder(panel).with_range(1024, 65_535).with_initial_value(s.port.max(1024) as i32).with_size(Size::new(120, -1)).build();
    row(sizer, &port_label, &port);

    // The adapters: VPNs are chosen the first time; after that, what was chosen.
    let adapters_found = crate::remote::net::adapters();
    let chosen = if s.interfaces.is_empty() { crate::remote::net::default_interfaces(&adapters_found) } else { s.interfaces.clone() };
    let adapters_label = StaticText::builder(panel).with_label("&Listen only on these network adapters:").build();
    sizer.add(&adapters_label, 0, SizerFlag::Left | SizerFlag::Right | SizerFlag::Top, 6);
    let mut adapters = Vec::new();
    let mut names = Vec::new();
    let mut trusted = Vec::new();
    for adapter in &adapters_found {
        if adapter.addresses.is_empty() && !chosen.iter().any(|c| c.eq_ignore_ascii_case(&adapter.name)) {
            continue;
        }
        let check = CheckBox::builder(panel)
            .with_label(&adapter.describe().replace('&', "&&"))
            .with_value(chosen.iter().any(|c| c.eq_ignore_ascii_case(&adapter.name)))
            .build();
        sizer.add(&check, 0, SizerFlag::Left | SizerFlag::Right, 12);
        adapters.push(check);
        names.push(adapter.name.clone());
        trusted.push(adapter.is_tailscale() || adapter.is_loopback());
    }
    if adapters.is_empty() {
        let none = StaticText::builder(panel).with_label("No network adapter with an address was found.").build();
        sizer.add(&none, 0, SizerFlag::Left | SizerFlag::Right, 12);
    }

    let cert_label = StaticText::builder(panel).with_label("Certificate &file of your own, PEM (blank for AccessTerm's own):").build();
    let cert_file = TextCtrl::builder(panel).with_value(&s.cert_file).with_size(Size::new(560, -1)).build();
    let cert_browse = Button::builder(panel).with_label("&Browse for certificate...").build();
    let key_label = StaticText::builder(panel).with_label("&Key file, PEM:").build();
    let key_file = TextCtrl::builder(panel).with_value(&s.key_file).with_size(Size::new(560, -1)).build();
    let key_browse = Button::builder(panel).with_label("Brow&se for key...").build();
    for (label, field, button) in [(&cert_label, &cert_file, &cert_browse), (&key_label, &key_file, &key_browse)] {
        sizer.add(label, 0, SizerFlag::Left | SizerFlag::Right | SizerFlag::Top, 6);
        let line = BoxSizer::builder(Orientation::Horizontal).build();
        line.add(field, 0, SizerFlag::AlignCenterVertical | SizerFlag::Right, 6);
        line.add(button, 0, SizerFlag::AlignCenterVertical, 0);
        sizer.add_sizer(&line, 0, SizerFlag::All, 6);
    }
    for (field, button, what) in [(cert_file, cert_browse, "certificate"), (key_file, key_browse, "key")] {
        button.on_click(move |_| {
            let picker = FileDialog::builder(&dialog)
                .with_message(&format!("The {what} file (PEM)"))
                .with_wildcard("PEM files (*.pem;*.crt;*.key)|*.pem;*.crt;*.key|All files (*.*)|*.*")
                .with_style(FileDialogStyle::Open | FileDialogStyle::FileMustExist)
                .build();
            if picker.show_modal() == ID_OK {
                if let Some(path) = picker.get_path() {
                    field.set_value(&path);
                }
            }
            field.set_focus();
        });
    }

    let fingerprint_label = StaticText::builder(panel)
        .with_label("Certificate fingerprint, SHA-256, to compare with the one your browser shows:")
        .build();
    let fingerprint = TextCtrl::builder(panel)
        .with_style(TextCtrlStyle::ReadOnly)
        .with_value(&crate::remote::cert::fingerprint(&s.cert_file).unwrap_or_else(|| "None yet: made when remote access starts".into()))
        .with_size(Size::new(740, -1))
        .build();
    sizer.add(&fingerprint_label, 0, SizerFlag::Left | SizerFlag::Right | SizerFlag::Top, 6);
    sizer.add(&fingerprint, 0, SizerFlag::Expand | SizerFlag::All, 6);
    let renew = Button::builder(panel).with_label("Make a &new certificate").build();
    sizer.add(&renew, 0, SizerFlag::All, 6);
    let ticked: Vec<(CheckBox, String)> = adapters.iter().copied().zip(names.iter().cloned()).collect();
    renew.on_click(move |_| {
        let (cert, key) = (crate::remote::cert::own_cert_path(), crate::remote::cert::own_key_path());
        let chosen: Vec<String> = ticked.iter().filter(|(c, _)| c.get_value()).map(|(_, n)| n.clone()).collect();
        match crate::remote::cert::make(&cert, &key, &crate::remote::net::chosen_addresses(&chosen)) {
            Ok(()) => {
                fingerprint.set_value(&crate::remote::cert::fingerprint("").unwrap_or_default());
                // A running server takes it up now.
                let _ = crate::remote::configure();
                crate::speech::speak("New certificate made. Browsers will ask about it again.", true);
            }
            Err(e) => warn(&dialog, &format!("The certificate could not be made: {e}"), "Remote Access"),
        }
        fingerprint.set_focus();
    });

    let status = crate::remote::status_lines();
    let status_text = if status.is_empty() {
        "Remote access is off.".to_string()
    } else {
        status.iter().map(|l| if l.starts_with("https://") { format!("Open {l}") } else { l.clone() }).collect::<Vec<_>>().join("\n")
    };
    let status_label = StaticText::builder(panel).with_label("&Addresses to open in a browser:").build();
    let status_field = TextCtrl::builder(panel)
        .with_style(TextCtrlStyle::MultiLine | TextCtrlStyle::ReadOnly)
        .with_value(&status_text)
        .with_size(Size::new(740, 70))
        .build();
    sizer.add(&status_label, 0, SizerFlag::Left | SizerFlag::Right | SizerFlag::Top, 6);
    sizer.add(&status_field, 0, SizerFlag::Expand | SizerFlag::All, 6);

    RemoteControls { enabled, username, password, confirm, port, adapters, names, trusted, cert_file, key_file }
}

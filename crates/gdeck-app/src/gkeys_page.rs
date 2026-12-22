//! The G-Key Macros tab: a profile picker (all apps, or one app), one row
//! per G-key, and the recorder for key combinations and sequences.

use crate::gkeys::{self, Action, Binding, Repeat};
use adw::prelude::*;
use gdeck_core::uinput::{self, Step};
use gtk::glib;
use std::cell::RefCell;
use std::rc::Rc;

thread_local! {
    /// Profile last shown (None = all apps), kept across page switches.
    static PROFILE: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub fn page(toasts: adw::ToastOverlay) -> gtk::Widget {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 24);

    let top = adw::PreferencesGroup::builder()
        .title("G-keys")
        .description("Macros gdeck plays while it runs. An app profile applies while that app is in front; keys it leaves on \u{201c}Same as all apps\u{201d} do what All apps says.")
        .build();
    let profile_row = adw::ActionRow::builder().title("Profile").build();
    let profiles = gtk::DropDown::builder().valign(gtk::Align::Center).build();
    let add = gtk::Button::builder().icon_name("list-add-symbolic").tooltip_text("Add a profile for an app").valign(gtk::Align::Center).build();
    let remove = gtk::Button::builder().icon_name("user-trash-symbolic").tooltip_text("Remove this app profile").valign(gtk::Align::Center).build();
    add.add_css_class("flat");
    remove.add_css_class("flat");
    profile_row.add_suffix(&profiles);
    profile_row.add_suffix(&add);
    profile_row.add_suffix(&remove);
    top.add(&profile_row);
    if !gkeys::remap_installed() {
        let note = adw::ActionRow::builder()
            .title("The desktop also sees the G-keys")
            .subtitle("They still send F13\u{2013}F21, so G8 mutes the microphone and G9 turns the touchpad on or off even with a macro. Install data/70-gdeck-gkeys.hwdb to stop that.")
            .build();
        note.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));
        top.add(&note);
    }
    page.append(&top);

    let keys_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    page.append(&keys_box);

    let state = Rc::new(PageState { profiles: profiles.clone(), keys_box, remove: remove.clone(), toasts });
    state.fill_profiles();
    {
        let state = state.clone();
        profiles.connect_selected_notify(move |_| state.show_selected());
    }
    {
        let state = state.clone();
        add.connect_clicked(move |b| state.ask_new_app(b));
    }
    {
        let state = state.clone();
        remove.connect_clicked(move |_| {
            let Some(app) = PROFILE.with(|p| p.borrow().clone()) else { return };
            if let Err(e) = gkeys::remove_app(&app) {
                state.toasts.add_toast(adw::Toast::new(&format!("Could not save G-keys: {e}")));
            }
            PROFILE.with(|p| *p.borrow_mut() = None);
            state.fill_profiles();
        });
    }
    page.upcast()
}

struct PageState {
    profiles: gtk::DropDown,
    keys_box: gtk::Box,
    remove: gtk::Button,
    toasts: adw::ToastOverlay,
}

impl PageState {
    /// Fill the profile list and show the remembered profile.
    fn fill_profiles(&self) {
        let apps = gkeys::apps();
        let mut names = vec!["All apps".to_string()];
        names.extend(apps.iter().cloned());
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let current = PROFILE.with(|p| p.borrow().clone());
        let index = current.as_ref().and_then(|c| apps.iter().position(|a| a == c)).map_or(0, |i| i + 1);
        self.profiles.set_model(Some(&gtk::StringList::new(&refs)));
        self.profiles.set_selected(index as u32);
        self.show_selected();
    }

    fn show_selected(&self) {
        let apps = gkeys::apps();
        let app = (self.profiles.selected() as usize).checked_sub(1).and_then(|i| apps.get(i).cloned());
        PROFILE.with(|p| *p.borrow_mut() = app.clone());
        self.remove.set_visible(app.is_some());
        while let Some(child) = self.keys_box.first_child() {
            self.keys_box.remove(&child);
        }
        self.keys_box.append(&bindings_group(app, self.toasts.clone()));
    }

    fn ask_new_app(self: &Rc<Self>, anchor: &gtk::Button) {
        let open = gkeys::open_apps();
        let dialog = adw::AlertDialog::new(
            Some("Profile for an app"),
            Some("Its G-keys apply while the app is in front. Pick an open app, or type the name its windows report (the window class)."),
        );
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let refs: Vec<&str> = open.iter().map(String::as_str).collect();
        let list = gtk::DropDown::from_strings(&refs);
        list.set_visible(!open.is_empty());
        let entry = gtk::Entry::builder().placeholder_text("or type a name, e.g. steam").build();
        body.append(&list);
        body.append(&entry);
        dialog.set_extra_child(Some(&body));
        dialog.add_responses(&[("cancel", "Cancel"), ("add", "Add profile")]);
        dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("add"));
        let state = self.clone();
        dialog.connect_response(None, move |_, response| {
            if response != "add" {
                return;
            }
            let typed = entry.text().trim().to_string();
            let name = if !typed.is_empty() {
                typed
            } else {
                match open.get(list.selected() as usize) {
                    Some(n) => n.clone(),
                    None => return,
                }
            };
            if let Err(e) = gkeys::add_app(&name) {
                state.toasts.add_toast(adw::Toast::new(&format!("Could not save G-keys: {e}")));
            }
            PROFILE.with(|p| *p.borrow_mut() = Some(name));
            state.fill_profiles();
        });
        dialog.present(Some(anchor));
    }
}

fn bindings_group(app: Option<String>, toasts: adw::ToastOverlay) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    for i in 0..gkeys::COUNT {
        group.add(&binding_row(app.clone(), i, toasts.clone()));
    }
    group
}

fn binding_row(app: Option<String>, i: usize, toasts: adw::ToastOverlay) -> adw::ActionRow {
    let binding = gkeys::get(app.as_deref(), i);
    let row = adw::ActionRow::builder().title(format!("G{}", i + 1)).build();
    row.set_subtitle(&match (i, app.is_some()) {
        (_, true) => format!("in {}", app.as_deref().unwrap_or_default()),
        // What the desktop does with F20 and F21 (X keyboard layout).
        (7, false) => format!("{} on its own: mutes the microphone", gkeys::default_key(i)),
        (8, false) => format!("{} on its own: turns the touchpad on or off", gkeys::default_key(i)),
        _ => format!("{} on its own", gkeys::default_key(i)),
    });

    let mut kinds: Vec<String> = Action::KINDS.iter().map(|s| s.to_string()).collect();
    kinds[0] = if app.is_some() { "Same as all apps".into() } else { format!("Default ({})", gkeys::default_key(i)) };
    let kind_refs: Vec<&str> = kinds.iter().map(String::as_str).collect();
    let kind = gtk::DropDown::from_strings(&kind_refs);
    kind.set_valign(gtk::Align::Center);
    kind.set_selected(binding.action.kind() as u32);

    let preset_labels: Vec<&str> = gkeys::PRESETS.iter().map(|p| p.label).collect();
    let preset = gtk::DropDown::from_strings(&preset_labels);
    preset.set_valign(gtk::Align::Center);
    if let Action::Preset(id) = &binding.action {
        if let Some(pos) = gkeys::PRESETS.iter().position(|p| p.id == id) {
            preset.set_selected(pos as u32);
        }
    }

    let entry = gtk::Entry::builder().valign(gtk::Align::Center).width_chars(30).build();
    if matches!(binding.action, Action::Keys(_) | Action::Text(_) | Action::Run(_) | Action::Sequence(_)) {
        entry.set_text(&binding.action.value().replace('\n', "\\n"));
    }
    let record = gtk::Button::builder().icon_name("media-record-symbolic").valign(gtk::Align::Center).build();
    record.add_css_class("flat");

    let repeat = gtk::DropDown::from_strings(&Repeat::LABELS);
    repeat.set_valign(gtk::Align::Center);
    repeat.set_tooltip_text(Some("Once: plays on each press (a key combination stays held while you hold the G-key). While held: plays again and again. Toggle: press to start, press again to stop."));
    repeat.set_selected(binding.repeat.index() as u32);

    row.add_suffix(&kind);
    row.add_suffix(&preset);
    row.add_suffix(&entry);
    row.add_suffix(&record);
    row.add_suffix(&repeat);

    let shape = {
        let (preset, entry, record, repeat) = (preset.clone(), entry.clone(), record.clone(), repeat.clone());
        move |k: u32| {
            preset.set_visible(k == 2);
            entry.set_visible(matches!(k, 1 | 3 | 4 | 5));
            record.set_visible(matches!(k, 1 | 5));
            record.set_tooltip_text(Some(if k == 1 { "Press the combination" } else { "Record keys and clicks" }));
            repeat.set_visible(matches!(k, 1 | 2 | 3 | 5));
            entry.set_placeholder_text(Some(match k {
                1 => "ctrl+shift+t",
                3 => "Text to type (\\n for Enter)",
                4 => "Command, e.g. gnome-calculator",
                5 => "+a 40 -a (record it)",
                _ => "",
            }));
        }
    };
    shape(kind.selected());

    let store = {
        let (kind, preset, entry, repeat) = (kind.clone(), preset.clone(), entry.clone(), repeat.clone());
        move || {
            let k = kind.selected() as usize;
            let value = match k {
                2 => gkeys::PRESETS.get(preset.selected() as usize).map(|p| p.id.to_string()).unwrap_or_default(),
                3 => entry.text().replace("\\n", "\n"),
                _ => entry.text().to_string(),
            };
            let binding = Binding { action: Action::from_parts(k, &value), repeat: Repeat::from_index(repeat.selected() as usize) };
            if let Some(problem) = binding.action.problem() {
                entry.add_css_class("error");
                entry.set_tooltip_text(Some(&problem));
                return;
            }
            entry.remove_css_class("error");
            entry.set_tooltip_text(None);
            if let Err(e) = gkeys::set(app.as_deref(), i, binding) {
                toasts.add_toast(adw::Toast::new(&format!("Could not save G-keys: {e}")));
            }
        }
    };
    let store = Rc::new(store);

    {
        let (store, entry, record) = (store.clone(), entry.clone(), record.clone());
        kind.connect_selected_notify(move |k| {
            shape(k.selected());
            if k.selected() != 2 && entry.text().is_empty() && matches!(k.selected(), 1 | 3 | 4 | 5) {
                // Wait for something to play before saving.
                if matches!(k.selected(), 1 | 5) {
                    record.emit_clicked();
                } else {
                    entry.grab_focus();
                }
                return;
            }
            store();
        });
    }
    {
        let store = store.clone();
        preset.connect_selected_notify(move |_| store());
    }
    {
        let store = store.clone();
        repeat.connect_selected_notify(move |_| store());
    }
    {
        let store = store.clone();
        entry.connect_activate(move |_| store());
    }
    {
        let store = store.clone();
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(move |_| store());
        entry.add_controller(focus);
    }
    {
        let (store, entry, kind) = (store.clone(), entry.clone(), kind.clone());
        record.connect_clicked(move |b| {
            let (store, entry) = (store.clone(), entry.clone());
            record_dialog(b.upcast_ref(), kind.selected() == 1, move |text| {
                entry.set_text(&text);
                store();
            });
        });
    }
    row
}

/// What the recorder has caught so far.
#[derive(Default)]
struct Recording {
    steps: Vec<Step>,
    last_time: Option<u32>,
    down: Vec<u16>,
    /// Combination mode: keys in the order they went down.
    combo: Vec<u16>,
    finished: bool,
}

impl Recording {
    fn wait_since(&mut self, time: u32) {
        if let Some(last) = self.last_time {
            let ms = time.wrapping_sub(last);
            if ms > 0 {
                self.steps.push(Step::Wait(ms));
            }
        }
        self.last_time = Some(time);
    }

    fn text(&self, combo: bool) -> String {
        if combo {
            self.combo.iter().map(|&c| uinput::key_name(c)).collect::<Vec<_>>().join("+")
        } else {
            uinput::format_sequence(&self.steps)
        }
    }
}

/// Mouse button numbers from GTK to Linux button codes.
fn button_code(button: u32) -> Option<u16> {
    match button {
        1 => Some(uinput::BTN_LEFT),
        3 => Some(uinput::BTN_LEFT + 1),
        2 => Some(uinput::BTN_LEFT + 2),
        8 => Some(uinput::BTN_LEFT + 3),
        9 => Some(uinput::BTN_LEFT + 4),
        _ => None,
    }
}

/// Record a key combination (`combo`) or a sequence of keys and clicks with
/// their delays; `done` gets the text form when the user accepts it.
fn record_dialog(anchor: &gtk::Widget, combo: bool, done: impl Fn(String) + 'static) {
    let dialog = adw::Dialog::builder()
        .title(if combo { "Press a key combination" } else { "Record a sequence" })
        .content_width(560)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(12);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    let hint = gtk::Label::builder()
        .label(if combo {
            "Hold the keys together, then let go. Every key counts, Escape and Tab too."
        } else {
            "Type, and click in the box below for mouse buttons. The pauses between steps are kept; you can edit them afterwards."
        })
        .wrap(true)
        .xalign(0.0)
        .build();
    let shown = gtk::Label::builder().label("Waiting for keys\u{2026}").wrap(true).xalign(0.0).selectable(false).build();
    shown.add_css_class("monospace");
    body.append(&hint);
    body.append(&shown);
    let pad = gtk::Frame::builder().height_request(110).build();
    let pad_label = gtk::Label::new(Some("Click here to record mouse buttons"));
    pad_label.add_css_class("dim-label");
    pad.set_child(Some(&pad_label));
    pad.set_visible(!combo);
    body.append(&pad);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    buttons.set_halign(gtk::Align::End);
    let again = gtk::Button::with_label("Start over");
    let accept = gtk::Button::with_label("Use this");
    accept.add_css_class("suggested-action");
    accept.set_sensitive(false);
    buttons.append(&again);
    buttons.append(&accept);
    body.append(&buttons);
    view.set_content(Some(&body));
    dialog.set_child(Some(&view));

    let rec = Rc::new(RefCell::new(Recording::default()));
    let refresh = {
        let (rec, shown, accept) = (rec.clone(), shown.clone(), accept.clone());
        move || {
            let r = rec.borrow();
            let text = r.text(combo);
            shown.set_label(if text.is_empty() { "Waiting for keys\u{2026}" } else { &text });
            accept.set_sensitive(!text.is_empty() && (!combo || r.finished));
        }
    };
    let refresh = Rc::new(refresh);

    // Capture phase: keys are recorded, never acted on (Escape doesn't close).
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let (rec, refresh) = (rec.clone(), refresh.clone());
        keys.connect_key_pressed(move |ctrl, _, keycode, _| {
            let Some(code) = keycode.checked_sub(8).and_then(|c| u16::try_from(c).ok()) else { return glib::Propagation::Stop };
            let mut r = rec.borrow_mut();
            if r.down.contains(&code) {
                return glib::Propagation::Stop; // auto-repeat
            }
            if combo {
                if r.finished {
                    *r = Recording::default();
                }
                r.combo.push(code);
            } else {
                r.wait_since(ctrl.current_event_time());
                r.steps.push(Step::Down(code));
            }
            r.down.push(code);
            drop(r);
            refresh();
            glib::Propagation::Stop
        });
    }
    {
        let (rec, refresh) = (rec.clone(), refresh.clone());
        keys.connect_key_released(move |ctrl, _, keycode, _| {
            let Some(code) = keycode.checked_sub(8).and_then(|c| u16::try_from(c).ok()) else { return };
            let mut r = rec.borrow_mut();
            if !r.down.contains(&code) {
                return;
            }
            r.down.retain(|&c| c != code);
            if combo {
                r.finished = r.down.is_empty();
            } else {
                r.wait_since(ctrl.current_event_time());
                r.steps.push(Step::Up(code));
            }
            drop(r);
            refresh();
        });
    }
    dialog.add_controller(keys);

    let clicks = gtk::GestureClick::builder().button(0).build();
    {
        let (rec, refresh) = (rec.clone(), refresh.clone());
        clicks.connect_pressed(move |g, _, _, _| {
            let Some(code) = button_code(g.current_button()) else { return };
            let mut r = rec.borrow_mut();
            r.wait_since(g.current_event_time());
            r.steps.push(Step::Down(code));
            drop(r);
            refresh();
        });
    }
    {
        let (rec, refresh) = (rec.clone(), refresh.clone());
        clicks.connect_released(move |g, _, _, _| {
            let Some(code) = button_code(g.current_button()) else { return };
            let mut r = rec.borrow_mut();
            r.wait_since(g.current_event_time());
            r.steps.push(Step::Up(code));
            drop(r);
            refresh();
        });
    }
    pad.add_controller(clicks);

    {
        let (rec, refresh) = (rec.clone(), refresh.clone());
        again.connect_clicked(move |_| {
            *rec.borrow_mut() = Recording::default();
            refresh();
        });
    }
    {
        let (rec, dialog) = (rec.clone(), dialog.clone());
        accept.connect_clicked(move |_| {
            let mut r = rec.borrow_mut();
            // A sequence never ends with a key still down.
            let still_down = std::mem::take(&mut r.down);
            for code in still_down.into_iter().rev() {
                r.steps.push(Step::Up(code));
            }
            let text = r.text(combo);
            drop(r);
            done(text);
            dialog.close();
        });
    }
    dialog.present(Some(anchor));
}

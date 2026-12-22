//! gdeck's own dark "gaming" look, layered over libadwaita.
//! libadwaita 1.6+ exposes its palette as CSS variables, so overriding them
//! restyles every standard widget; the rest adds gdeck-specific touches.


const CSS: &str = r#"
:root {
    --gd-cyan: #00e1ff;
    --gd-magenta: #ff2fd2;
    --gd-bg: #0c0e13;
    --gd-surface: #141821;
    --gd-surface-2: #1b2030;
    --gd-line: rgba(0, 225, 255, 0.14);

    --accent-bg-color: var(--gd-cyan);
    --accent-fg-color: #00141a;
    --accent-color: #5eeaff;
    --window-bg-color: var(--gd-bg);
    --window-fg-color: #e8edf5;
    --view-bg-color: var(--gd-bg);
    --view-fg-color: #e8edf5;
    --headerbar-bg-color: var(--gd-bg);
    --headerbar-fg-color: #e8edf5;
    --headerbar-shade-color: transparent;
    --sidebar-bg-color: #090b0f;
    --sidebar-fg-color: #e8edf5;
    --sidebar-shade-color: transparent;
    --card-bg-color: var(--gd-surface);
    --card-fg-color: #e8edf5;
    --popover-bg-color: var(--gd-surface-2);
    --dialog-bg-color: var(--gd-surface);
    --success-bg-color: #12c27a;
    --success-color: #3ff0a0;
    --destructive-bg-color: #ff3b5c;
}

/* Brand mark in the sidebar header */
.gd-brand {
    font-weight: 900;
    font-size: 1.25em;
    letter-spacing: 0.32em;
    color: var(--gd-cyan);
    text-shadow: 0 0 12px rgba(0, 225, 255, 0.55);
}
.gd-brand-sub {
    font-size: 0.7em;
    letter-spacing: 0.25em;
    color: var(--gd-magenta);
}

/* Device list */
.navigation-sidebar {
    background: transparent;
}
.navigation-sidebar > row {
    margin: 4px 8px;
    border-radius: 10px;
    border: 1px solid transparent;
    background: var(--gd-surface);
}
.navigation-sidebar > row:hover {
    border-color: var(--gd-line);
}
.navigation-sidebar > row:selected {
    background: linear-gradient(100deg, rgba(0, 225, 255, 0.16), rgba(255, 47, 210, 0.10));
    border-color: rgba(0, 225, 255, 0.55);
    box-shadow: 0 0 14px rgba(0, 225, 255, 0.25);
}
.navigation-sidebar > row .title {
    font-weight: 700;
}

/* Battery bar */
levelbar.gd-battery trough {
    min-height: 5px;
    min-width: 44px;
    border-radius: 3px;
    background: rgba(255, 255, 255, 0.07);
}
levelbar.gd-battery block.filled {
    border-radius: 3px;
    background: linear-gradient(90deg, var(--gd-cyan), var(--gd-magenta));
    box-shadow: 0 0 6px rgba(0, 225, 255, 0.6);
}
levelbar.gd-battery block.low {
    border-radius: 3px;
    background: #ff3b5c;
    box-shadow: 0 0 6px rgba(255, 59, 92, 0.7);
}
levelbar.gd-battery block.empty {
    background: transparent;
}

/* Page headings */
preferencesgroup > box > box > box > label.heading,
preferencesgroup .heading,
label.gd-section {
    text-transform: uppercase;
    letter-spacing: 0.18em;
    font-size: 0.8em;
    font-weight: 800;
    color: var(--gd-cyan);
}
.boxed-list, .boxed-list-separate > row, list.boxed-list {
    border: 1px solid var(--gd-line);
    border-radius: 12px;
    background: var(--gd-surface);
}
.content-title {
    font-weight: 800;
    letter-spacing: 0.06em;
}

/* Primary actions glow */
.suggested-action, row.button.suggested-action {
    background: linear-gradient(100deg, var(--gd-cyan), #4c7dff 55%, var(--gd-magenta));
    color: #04121a;
    font-weight: 800;
    box-shadow: 0 0 16px rgba(0, 225, 255, 0.35);
}
.suggested-action:hover, row.button.suggested-action:hover {
    box-shadow: 0 0 22px rgba(255, 47, 210, 0.45);
}

switch:checked {
    box-shadow: 0 0 10px rgba(0, 225, 255, 0.5);
}

/* Per-key painter */
.gd-painter {
    border: 1px solid var(--gd-line);
    border-radius: 12px;
    background: #07090c;
    padding: 12px;
}
.gd-key {
    min-width: 0;
    min-height: 0;
    padding: 0;
    border-radius: 5px;
    border: 1px solid rgba(255, 255, 255, 0.10);
    font-size: 9px;
    font-weight: 700;
    box-shadow: none;
}
.gd-key:hover {
    border-color: #ffffff;
    box-shadow: 0 0 8px rgba(255, 255, 255, 0.5);
}
.gd-swatch {
    min-width: 24px;
    min-height: 24px;
    padding: 0;
    border-radius: 12px;
    border: 2px solid rgba(255, 255, 255, 0.18);
}
.gd-swatch:hover {
    border-color: #ffffff;
}
"#;

/// Apply the theme to the whole app. Call once, after the app has a display.
pub fn apply() {
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

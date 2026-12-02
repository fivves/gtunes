use super::prelude::*;

#[derive(Clone, Debug)]
pub(crate) struct WaveformVisual {
    pub(crate) peaks: Vec<f32>,
    pub(crate) progress: f64,
    pub(crate) loaded_key: Option<WaveformKey>,
    pub(crate) loading_key: Option<WaveformKey>,
    /// 0..1 ramp that grows the bars out of the centre line when a waveform
    /// arrives, so a cached or freshly generated shape does not pop into a
    /// finished picture.
    pub(crate) reveal: f64,
    /// Bumped every time a reveal starts, so a tick loop left over from the
    /// previous waveform stops instead of fighting the new ramp.
    pub(crate) reveal_generation: u64,
}

pub(crate) const PLAYER_ACTION_EDGE_INSET: i32 = 0;

pub(crate) const ACTION_PANEL_WIDTH: i32 = 130;

/// How wide the right-edge action rail is when the player bar's actions move into
/// it: a 28px button plus a little breathing room, since it sits INSIDE the bar
/// beside the waveform rather than spanning the window.
pub(crate) const ACTION_RAIL_WIDTH: i32 = 36;

pub(crate) fn build_player_bar(state: Rc<RefCell<UiState>>) -> gtk::Box {
    let player = gtk::Box::new(Orientation::Horizontal, 14);
    player.add_css_class("player-bar");
    player.set_valign(Align::Start);

    let transport = gtk::Box::new(Orientation::Horizontal, 2);
    transport.add_css_class("transport");
    transport.set_valign(Align::Center);
    let previous = icon_button("media-skip-backward-symbolic", "Previous track");
    {
        let state = state.clone();
        previous.connect_clicked(move |_| {
            play_previous_track(&state);
        });
    }
    transport.append(&previous);
    let play = icon_button("media-playback-start-symbolic", "Play");
    play.add_css_class("play-button");
    state.borrow_mut().play_button = Some(play.clone());
    {
        let state = state.clone();
        play.connect_clicked(move |_| {
            toggle_play_pause(&state);
        });
    }
    let play_overlay = gtk::Overlay::new();
    play_overlay.set_child(Some(&play));
    let loading_spinner = gtk::Spinner::new();
    loading_spinner.add_css_class("play-loading-spinner");
    loading_spinner.set_halign(Align::Center);
    loading_spinner.set_valign(Align::Center);
    // Stay visible and allocated: the overlay allocates an overlay child once,
    // and a spinner that was hidden at that moment keeps a 0x0 allocation when
    // it is shown later, so it draws nothing at all (a blank play button while
    // a track loads). Opacity is what hides it, not visibility.
    loading_spinner.set_opacity(0.0);
    // ...and because it is always allocated it now sits on top of the button's
    // middle, so it must not swallow the click: can_target(FALSE) makes it
    // transparent to input and the press reaches the play button underneath.
    loading_spinner.set_can_target(false);
    loading_spinner.set_can_focus(false);
    play_overlay.add_overlay(&loading_spinner);
    state.borrow_mut().loading_spinner = Some(loading_spinner);
    transport.append(&play_overlay);
    let next = icon_button("media-skip-forward-symbolic", "Next track");
    {
        let state = state.clone();
        next.connect_clicked(move |_| {
            play_next_track(&state);
        });
    }
    transport.append(&next);
    player.append(&transport);

    let wave = gtk::Box::new(Orientation::Vertical, 7);
    wave.add_css_class("wave-card");
    wave.set_hexpand(true);
    wave.set_halign(Align::Fill);

    let wave_track = gtk::Box::new(Orientation::Vertical, 2);
    wave_track.set_halign(Align::Center);
    wave_track.set_hexpand(true);
    state.borrow().now_title.set_xalign(0.5);
    state.borrow().now_title.set_halign(Align::Center);
    state.borrow().now_title.set_single_line_mode(true);
    state.borrow().now_title.set_lines(1);
    state.borrow().now_meta.set_xalign(0.5);
    state.borrow().now_meta.set_halign(Align::Center);
    state.borrow().now_meta.set_single_line_mode(true);
    state.borrow().now_meta.set_lines(1);
    state
        .borrow()
        .now_meta
        .set_cursor_from_name(Some("pointer"));
    state.borrow().playback_status.set_xalign(0.5);
    state.borrow().playback_status.set_halign(Align::Center);
    state.borrow().playback_status.set_single_line_mode(true);
    state.borrow().playback_status.set_lines(1);
    {
        let state_click = state.clone();
        let click = gtk::GestureClick::new();
        click.connect_pressed(move |_, _, _, _| {
            if state_click.borrow().playback_session.mode.is_radio() {
                set_library_page(&state_click, LibraryPage::Radio);
            } else {
                scroll_to_now_playing(&state_click);
            }
        });
        state.borrow().now_title.add_controller(click);
        state
            .borrow()
            .now_title
            .set_cursor_from_name(Some("pointer"));
    }
    {
        let state_click = state.clone();
        state
            .borrow()
            .now_meta
            .connect_activate_link(move |_, uri| {
                match uri {
                    "gtunes:artist" => navigate_to_now_playing_artist(&state_click),
                    "gtunes:album" => navigate_to_now_playing_album(&state_click),
                    _ => {}
                }
                gtk::glib::Propagation::Stop
            });
    }
    wave_track.append(&state.borrow().now_title);
    wave_track.append(&state.borrow().now_meta);
    wave_track.append(&state.borrow().playback_status);
    wave.append(&wave_track);

    let wave_area = waveform_widget(state.clone());
    state.borrow_mut().wave_area = Some(wave_area.clone());
    wave.append(&wave_area);

    let wave_footer = gtk::Box::new(Orientation::Horizontal, 8);
    wave_footer.append(&state.borrow().elapsed_label);
    let wave_footer_spacer = gtk::Box::new(Orientation::Horizontal, 0);
    wave_footer_spacer.set_hexpand(true);
    wave_footer.append(&wave_footer_spacer);
    state.borrow().remaining_label.set_xalign(1.0);
    wave_footer.append(&state.borrow().remaining_label);
    wave.append(&wave_footer);
    player.append(&wave);

    let actions = gtk::Overlay::new();
    actions.set_valign(Align::Fill);
    actions.set_halign(Align::End);
    actions.set_hexpand(false);
    actions.set_size_request(ACTION_PANEL_WIDTH, -1);

    let search_centerer = gtk::Box::new(Orientation::Vertical, 0);
    search_centerer.set_valign(Align::Center);

    let search = gtk::SearchEntry::new();
    search.add_css_class("search");
    search.set_hexpand(true);
    search.set_halign(Align::Fill);
    search.set_size_request(0, -1);
    search.set_placeholder_text(Some("Search library"));
    {
        let state = state.clone();
        search.connect_search_changed(move |entry| {
            set_search_query(&state, entry.text().trim());
        });
    }
    state.borrow_mut().search_entry = Some(search.clone());
    search_centerer.append(&search);
    actions.set_child(Some(&search_centerer));

    let utility_row = gtk::Box::new(Orientation::Horizontal, 4);
    utility_row.set_halign(Align::End);
    utility_row.set_valign(Align::Start);
    utility_row.set_margin_end(PLAYER_ACTION_EDGE_INSET);

    let shuffle = icon_button("media-playlist-shuffle-symbolic", "Shuffle");
    shuffle.add_css_class("toolbar-button");
    shuffle.add_css_class("shuffle-toggle");
    shuffle.add_css_class("shuffle-off");
    {
        let state = state.clone();
        shuffle.connect_clicked(move |_| {
            toggle_shuffle(&state);
        });
    }
    state.borrow_mut().shuffle_button = Some(shuffle.clone());
    utility_row.append(&shuffle);

    let cast = cast_menu_button(state.clone());
    utility_row.append(&cast);

    let settings = settings_menu_button(state.clone());
    utility_row.append(&settings);

    actions.add_overlay(&utility_row);

    player.append(&actions);

    // Narrow tiers have no room for the search field in the bar, so it moves to
    // the right-edge icon rail and this button opens it. The field is the real
    // one, re-parented into the popover by `layout::move_player_actions`, so
    // there is only ever one live search entry wired to the same state.
    let compact_content = gtk::Box::new(Orientation::Vertical, 6);
    compact_content.add_css_class("compact-menu-content");
    compact_content.set_size_request(240, -1);
    let compact_popover = gtk::Popover::new();
    compact_popover.add_css_class("compact-menu-popover");
    compact_popover.set_child(Some(&compact_content));
    let compact_menu = gtk::MenuButton::builder()
        .icon_name("system-search-symbolic")
        .tooltip_text("Search library")
        .build();
    compact_menu.add_css_class("icon-button");
    compact_menu.add_css_class("toolbar-button");
    compact_menu.add_css_class("compact-menu-button");
    compact_menu.set_popover(Some(&compact_popover));
    compact_menu.set_visible(true);

    // The rail lives at the right END OF THE BAR, beside the waveform: the icons
    // the bar cannot fit in its top-right corner stack into that column instead
    // of disappearing. It is hidden here and shown by the layout tier.
    let action_rail = gtk::Box::new(Orientation::Vertical, 4);
    action_rail.add_css_class("action-rail");
    action_rail.set_halign(Align::End);
    action_rail.set_valign(Align::Center);
    action_rail.set_size_request(ACTION_RAIL_WIDTH, -1);
    action_rail.set_visible(false);
    action_rail.append(&compact_menu);
    player.append(&action_rail);

    {
        let mut ui = state.borrow_mut();
        ui.player_actions = Some(actions.clone());
        ui.player_search_box = Some(search_centerer.clone());
        ui.player_utility_row = Some(utility_row.clone());
        ui.compact_menu = Some(compact_menu.clone());
        ui.compact_menu_content = Some(compact_content.clone());
        ui.action_rail = Some(action_rail.clone());
        ui.player_bar = Some(player.clone());
    }

    player
}

/// The settings toggle. It opens the in-window settings panel (see
/// `settings_panel.rs`) rather than a popover, so the menu cannot be drawn
/// outside the app window.
pub(crate) fn settings_menu_button(state: Rc<RefCell<UiState>>) -> gtk::ToggleButton {
    let settings = gtk::ToggleButton::builder()
        .icon_name("emblem-system-symbolic")
        .tooltip_text("Settings")
        .build();
    settings.add_css_class("icon-button");
    settings.add_css_class("toolbar-button");
    settings.add_css_class("settings-menu-button");

    {
        let state = state.clone();
        settings.connect_toggled(move |button| {
            if button.is_active() {
                open_settings_panel(&state);
            } else {
                close_settings_panel(&state);
            }
        });
    }

    state.borrow_mut().settings_anchor = Some(settings.clone().upcast::<gtk::Widget>());
    settings
}

#[allow(deprecated)]
pub(crate) fn show_keyboard_shortcuts(parent: &gtk::Window) {
    let shortcuts = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title("Keyboard Shortcuts")
        .default_width(420)
        .resizable(false)
        .build();

    let content = gtk::Box::new(Orientation::Vertical, 0);
    content.add_css_class("shortcuts-dialog");
    content.set_margin_top(18);
    content.set_margin_bottom(18);
    content.set_margin_start(18);
    content.set_margin_end(18);

    let header = gtk::Box::new(Orientation::Horizontal, 12);
    header.add_css_class("shortcuts-header");
    header.set_halign(Align::Fill);

    let group_title = label("Library", "shortcuts-group-title");
    group_title.set_hexpand(true);
    group_title.set_halign(Align::Start);
    header.append(&group_title);

    let close = icon_button("window-close-symbolic", "Close keyboard shortcuts");
    close.add_css_class("toolbar-button");
    {
        let shortcuts = shortcuts.clone();
        close.connect_clicked(move |_| {
            shortcuts.close();
        });
    }
    header.append(&close);
    content.append(&header);

    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    for (title, accelerator) in [
        ("Search library", "<Control>F"),
        ("Tracks", "<Control>1"),
        ("Albums", "<Control>2"),
        ("Artists", "<Control>3"),
        ("Playlists", "<Control>4"),
        ("Radio", "<Control>5"),
        ("Toggle shuffle", "<Control>S"),
        ("Play selected search result", "Return"),
    ] {
        list.append(&shortcut_row(title, accelerator));
    }
    content.append(&list);

    shortcuts.set_child(Some(&content));
    shortcuts.present();
}

#[allow(deprecated)]
pub(crate) fn shortcut_row(title: &str, accelerator: &str) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_activatable(false);
    row.set_selectable(false);

    let content = gtk::Box::new(Orientation::Horizontal, 12);
    content.set_margin_top(10);
    content.set_margin_bottom(10);
    content.set_margin_start(12);
    content.set_margin_end(12);

    let title = label(title, "");
    title.set_hexpand(true);
    title.set_halign(Align::Start);
    content.append(&title);

    let shortcut = gtk::ShortcutLabel::new(accelerator);
    shortcut.set_halign(Align::End);
    content.append(&shortcut);

    row.set_child(Some(&content));
    row
}

pub(crate) fn show_about_window(parent: &gtk::Window) {
    let about = gtk::AboutDialog::builder()
        .transient_for(parent)
        .modal(true)
        .logo_icon_name(config::APP_ID)
        .program_name(config::APP_NAME)
        .authors([config::DEVELOPER_NAME])
        .version(config::VERSION)
        .comments("A GTK4/Libadwaita Jellyfin music streaming client for Linux.")
        .license_type(gtk::License::MitX11)
        .website("https://github.com/fivves/gtunes")
        .website_label("GitHub")
        .build();
    about.present();
}

pub(crate) fn update_now_playing_labels(state: &UiState) {
    if let Some(station) = current_radio_station(state) {
        state.now_title.set_text(&station.name);
        state
            .now_meta
            .set_text(&format!("{} | Radio stream", station.source_label()));
        state
            .playback_status
            .set_text(&radio_playback_status_text(state, &station));
        return;
    }

    if let Some(track) = current_display_track(state) {
        state.now_title.set_text(&track.title);
        state.now_meta.set_markup(&format!(
            "<a href=\"gtunes:artist\"><span underline=\"none\">{}</span></a> - <a href=\"gtunes:album\"><span underline=\"none\">{}</span></a>",
            gtk::glib::markup_escape_text(&track.artist),
            gtk::glib::markup_escape_text(&track.album)
        ));
        state
            .playback_status
            .set_text(&playback_status_text(state, track));
    } else {
        state.now_title.set_text("No track selected");
        if state.search_query.is_empty() {
            state.now_meta.set_text("Connect to Jellyfin to load music");
            state
                .playback_status
                .set_text("Jellyfin stream | Not playing");
        } else {
            state.now_meta.set_text("No search results");
            state.playback_status.set_text("Search returned no tracks");
        }
    }
}

pub(crate) fn radio_playback_status_text(state: &UiState, station: &RadioStation) -> String {
    if let Some(device) = state.active_cast_device.as_ref() {
        return if state.cast_is_playing {
            format!("▶ Casting radio to {}", device.name)
        } else {
            format!("⏸ Paused on {}", device.name)
        };
    }
    match state.playback.as_ref().map(PlaybackEngine::state) {
        Some(PlaybackState::Playing) => format!("Playing radio | {}", station.name),
        Some(PlaybackState::Paused) => format!("Paused radio | {}", station.name),
        Some(PlaybackState::Error(error)) => format!("Radio stream failed: {error}"),
        _ => format!("Radio stream | {}", station.name),
    }
}

pub(crate) fn playback_status_text(state: &UiState, track: &UiTrack) -> String {
    if let Some(device) = state.active_cast_device.as_ref() {
        return if state.cast_is_playing {
            format!("▶ Casting to {} | {}", device.name, track.quality)
        } else {
            format!("⏸ Paused on {}", device.name)
        };
    }

    match state.playback.as_ref().map(PlaybackEngine::state) {
        Some(PlaybackState::Playing) => {
            if state
                .playback
                .as_ref()
                .and_then(|playback| playback.current_stream_kind())
                == Some(PlaybackStreamKind::Transcode)
            {
                format!("Playing transcoded stream | {}", track.quality)
            } else {
                format!("Playing | {}", track.quality)
            }
        }
        Some(PlaybackState::Paused) => "Paused".to_string(),
        Some(PlaybackState::Error(error)) => format!("Playback failed: {error}"),
        _ if track.stream_url.is_some() => format!("Ready to stream | {}", track.quality),
        _ => "Track is missing a Jellyfin stream URL".to_string(),
    }
}

pub(crate) fn update_play_button(state: &UiState) {
    let Some(button) = state.play_button.as_ref() else {
        return;
    };

    // `GTUNES_FORCE_BUFFERING=1` pins the play button's loading state on, so the
    // spinner can be checked by eye without waiting for a real stream stall (the
    // state it renders in is otherwise only visible for a second or two).
    let is_buffering = std::env::var_os("GTUNES_FORCE_BUFFERING").is_some()
        || state
            .playback
            .as_ref()
            .map(PlaybackEngine::is_buffering)
            .unwrap_or(false);

    if let Some(spinner) = state.loading_spinner.as_ref() {
        if is_buffering {
            spinner.start();
            spinner.set_opacity(1.0);
            button.add_css_class("play-button-loading");
        } else {
            spinner.stop();
            spinner.set_opacity(0.0);
            button.remove_css_class("play-button-loading");
        }
    }

    let is_playing = if state.cast_session.is_some() {
        state.cast_is_playing
    } else {
        matches!(
            state.playback.as_ref().map(PlaybackEngine::state),
            Some(PlaybackState::Playing)
        )
    };

    if is_playing {
        button.set_icon_name("media-playback-pause-symbolic");
        button.set_tooltip_text(Some("Pause"));
    } else {
        button.set_icon_name("media-playback-start-symbolic");
        button.set_tooltip_text(Some("Play"));
    }
}

pub(crate) fn update_shuffle_button(state: &UiState) {
    let Some(button) = state.shuffle_button.as_ref() else {
        return;
    };

    if state.playback_session.shuffle_enabled {
        button.add_css_class("suggested-action");
        button.add_css_class("shuffle-on");
        button.remove_css_class("shuffle-off");
        button.set_tooltip_text(Some("Shuffle on"));
    } else {
        button.remove_css_class("suggested-action");
        button.remove_css_class("shuffle-on");
        button.add_css_class("shuffle-off");
        button.set_tooltip_text(Some("Shuffle"));
    }
}

pub(crate) fn load_selected_waveform(state: &Rc<RefCell<UiState>>) {
    let (key, stream_url, stream_http_headers, area, status, waveform) = {
        let ui = state.borrow();
        let track = current_display_track(&ui);
        let key = track.and_then(|track| {
            Some(WaveformKey {
                item_id: track.item_id.clone()?,
                media_source_id: track.media_source_id.clone()?,
            })
        });
        let stream_url = track.and_then(|track| track.stream_url.clone());
        let stream_http_headers = track
            .map(|track| track.stream_http_headers.clone())
            .unwrap_or_default();
        (
            key,
            stream_url,
            stream_http_headers,
            ui.wave_area.clone(),
            ui.waveform_status.clone(),
            ui.waveform.clone(),
        )
    };

    let Some(key) = key else {
        let mut visual = waveform.borrow_mut();
        visual.peaks.clear();
        visual.loaded_key = None;
        visual.loading_key = None;
        status.set_text("No track selected");
        if let Some(area) = area.as_ref() {
            area.queue_draw();
        }
        return;
    };
    let Some(stream_url) = stream_url else {
        let mut visual = waveform.borrow_mut();
        visual.peaks.clear();
        visual.loaded_key = None;
        visual.loading_key = None;
        status.set_text("No stream URL");
        if let Some(area) = area.as_ref() {
            area.queue_draw();
        }
        return;
    };

    {
        let mut visual = waveform.borrow_mut();
        if visual.loaded_key.as_ref() == Some(&key) || visual.loading_key.as_ref() == Some(&key) {
            return;
        }
        visual.peaks.clear();
        visual.progress = 0.0;
        visual.loaded_key = None;
        visual.loading_key = Some(key.clone());
    }
    status.set_text("Building waveform");
    if let Some(area) = area.as_ref() {
        area.queue_draw();
    }

    let (sender, receiver) = mpsc::channel();
    let request_key = key.clone();
    std::thread::spawn(move || {
        let result =
            crate::waveform::load_or_generate(request_key, &stream_url, &stream_http_headers);
        let _ = sender.send(result);
    });

    let state = state.clone();
    gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
        match receiver.try_recv() {
            Ok(Ok(summary)) => {
                apply_waveform_summary(&state, summary);
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                let ui = state.borrow();
                ui.waveform.borrow_mut().loading_key = None;
                ui.waveform_status.set_text("Waveform failed");
                if let Some(area) = ui.wave_area.as_ref() {
                    area.queue_draw();
                }
                tracing::warn!(%error, "failed to load waveform");
                gtk::glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => gtk::glib::ControlFlow::Break,
        }
    });
}

pub(crate) fn apply_waveform_summary(state: &Rc<RefCell<UiState>>, summary: WaveformSummary) {
    let ui = state.borrow();
    let generation = {
        let mut visual = ui.waveform.borrow_mut();
        if visual.loading_key.as_ref() != Some(&summary.key) {
            return;
        }
        visual.peaks = summary.peaks;
        visual.loaded_key = Some(summary.key);
        visual.loading_key = None;
        // Start from the centre line and grow: the shape is already complete at
        // this point, so without a ramp it just appears.
        visual.reveal = 0.0;
        visual.reveal_generation = visual.reveal_generation.wrapping_add(1);
        visual.reveal_generation
    };
    ui.waveform_status.set_text("Waveform loaded");
    if let Some(area) = ui.wave_area.as_ref() {
        animate_waveform_reveal(state, area, generation);
    }
}

/// Grow the bars from the centre line over a few frames. Runs off the frame
/// clock rather than the playback tick, so it stays smooth while a stream is
/// still buffering.
fn animate_waveform_reveal(state: &Rc<RefCell<UiState>>, area: &gtk::DrawingArea, generation: u64) {
    const REVEAL_DURATION: Duration = Duration::from_millis(420);
    let state = Rc::downgrade(state);
    let area = area.clone();
    let started = std::time::Instant::now();
    area.queue_draw();
    gtk::glib::timeout_add_local(Duration::from_millis(16), move || {
        let Some(state) = state.upgrade() else {
            return gtk::glib::ControlFlow::Break;
        };
        let elapsed = started.elapsed().as_secs_f64() / REVEAL_DURATION.as_secs_f64();
        let eased = 1.0 - (1.0 - elapsed.clamp(0.0, 1.0)).powi(3);
        {
            let ui = state.borrow();
            let mut visual = ui.waveform.borrow_mut();
            if visual.reveal_generation != generation {
                return gtk::glib::ControlFlow::Break;
            }
            visual.reveal = eased;
        }
        area.queue_draw();
        if elapsed + f64::EPSILON >= 1.0 {
            gtk::glib::ControlFlow::Break
        } else {
            gtk::glib::ControlFlow::Continue
        }
    });
}

pub(crate) fn seek_waveform(state: &Rc<RefCell<UiState>>, area: &gtk::DrawingArea, x: f64) {
    let width = area.allocated_width().max(1) as f64;
    let progress = (x / width).clamp(0.0, 1.0);
    let mut ui = state.borrow_mut();

    // Cast mode: seek on the Cast device
    if let Some(session) = ui.cast_session.as_ref() {
        let pos_secs = ui.cast_duration_secs * progress;
        session.seek(pos_secs);
        ui.cast_position_secs = pos_secs;
        let dur = ui.cast_duration_secs;
        ui.waveform.borrow_mut().progress = progress;
        ui.elapsed_label
            .set_text(&format_duration(Duration::from_secs_f64(pos_secs)));
        ui.remaining_label.set_text(&format!(
            "-{}",
            format_duration(Duration::from_secs_f64((dur - pos_secs).max(0.0)))
        ));
        if let Some(area) = ui.wave_area.as_ref() {
            area.queue_draw();
        }
        return;
    }

    let Some(duration) = ui.playback.as_ref().and_then(PlaybackEngine::duration) else {
        ui.waveform.borrow_mut().progress = progress;
        if let Some(area) = ui.wave_area.as_ref() {
            area.queue_draw();
        }
        return;
    };
    let position = duration.mul_f64(progress);
    let result = ui
        .playback
        .as_mut()
        .expect("playback duration came from playback")
        .seek(position);
    match result {
        Ok(()) => {
            ui.waveform.borrow_mut().progress = progress;
            ui.elapsed_label.set_text(&format_duration(position));
            ui.remaining_label.set_text(&format!(
                "-{}",
                format_duration(duration.saturating_sub(position))
            ));
            // Scrubbing fires this per drag event; the throttled save avoids a
            // sqlite write for every pixel of movement.
            save_playback_snapshot_if_due(&mut ui);
        }
        Err(error) => ui
            .playback_status
            .set_text(&format!("Seek failed: {error}")),
    }
    if let Some(area) = ui.wave_area.as_ref() {
        area.queue_draw();
    }
}

pub(crate) fn waveform_widget(state: Rc<RefCell<UiState>>) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.add_css_class("waveform");
    area.set_content_height(48);
    area.set_hexpand(true);
    area.set_tooltip_text(Some("Seek"));

    // Where the pointer is, as a fraction of the width, so the scrub line follows
    // it the way a DAW's playhead does before the seek is committed.
    let hover: Rc<RefCell<Option<f64>>> = Rc::new(RefCell::new(None));

    let draw_state = state.borrow().waveform.clone();
    let draw_hover = hover.clone();
    area.set_draw_func(move |area, cr, width, height| {
        // Both inks come from the theme: the accent from this widget's own `color`
        // (see `.waveform` in styles.rs) and the foreground from the wave card it
        // sits in. A theme switch or a new accent repaints correctly instead of
        // leaving a hardcoded blue behind.
        let accent = area.color();
        let foreground = area.parent().map_or(accent, |card| card.color());
        let (accent_r, accent_g, accent_b) = (
            accent.red() as f64,
            accent.green() as f64,
            accent.blue() as f64,
        );
        let (fg_r, fg_g, fg_b) = (
            foreground.red() as f64,
            foreground.green() as f64,
            foreground.blue() as f64,
        );

        let width = width as f64;
        let height = height as f64;
        let center = (height / 2.0).floor() + 0.5;
        let visual = draw_state.borrow();
        let progress = visual.progress.clamp(0.0, 1.0);
        let progress_x = width * progress;
        let hover_fraction = *draw_hover.borrow();
        let reveal = visual.reveal.clamp(0.0, 1.0);

        // The line the bars mirror around, so the shape reads as a waveform rather
        // than as a block of colour.
        cr.set_source_rgba(fg_r, fg_g, fg_b, 0.10);
        cr.set_line_width(1.0);
        cr.move_to(0.0, center);
        cr.line_to(width, center);
        let _ = cr.stroke();

        let samples = visual.peaks.as_slice();
        if samples.is_empty() {
            // No peaks generated yet: a flat line is honest, a fake shape is not.
            cr.set_source_rgba(fg_r, fg_g, fg_b, 0.22);
            cr.set_line_width(1.0);
            cr.move_to(0.0, center);
            cr.line_to(width, center);
            let _ = cr.stroke();
        } else {
            // The generator hands back RMS-weighted peaks, which for normal masters
            // sit around a fifth of the range: drawn straight they smother into a
            // thin smear. Normalise to the loudest bar so the dynamics fill the
            // height, with a floor so a near-silent item still shows a shape.
            let usable = (height - 10.0).max(6.0);
            let loudest = samples.iter().copied().fold(0.0_f32, f32::max).max(0.02);
            let gain = 1.0 / loudest as f64;
            let step = width / samples.len() as f64;
            let gap = (step * 0.34).clamp(0.8, 1.6);
            let bar_width = (step - gap).clamp(1.0, 3.0);
            let radius = (bar_width / 2.0).min(1.0);
            for (index, sample) in samples.iter().enumerate() {
                let x = index as f64 * step + gap / 2.0;
                // The reveal scales the height, so the shape grows out of the
                // centre line instead of appearing finished.
                let full_height = ((*sample as f64 * gain) * usable).clamp(2.0, usable);
                let bar_height = full_height * reveal;
                if bar_height < 0.6 {
                    continue;
                }
                if x + bar_width / 2.0 <= progress_x {
                    cr.set_source_rgba(accent_r, accent_g, accent_b, 1.0);
                } else {
                    cr.set_source_rgba(fg_r, fg_g, fg_b, 0.32);
                }
                rounded_rect(
                    cr,
                    x,
                    center - bar_height / 2.0,
                    bar_width,
                    bar_height,
                    radius,
                );
                let _ = cr.fill();
            }
        }

        if let Some(fraction) = hover_fraction {
            let x = (width * fraction).floor() + 0.5;
            cr.set_source_rgba(fg_r, fg_g, fg_b, 0.45);
            cr.set_line_width(1.0);
            cr.move_to(x, 3.0);
            cr.line_to(x, height - 3.0);
            let _ = cr.stroke();
        }

        // The playhead: a crisp full-height line on whole pixels, so it stays 2px
        // sharp instead of smearing across three.
        cr.set_source_rgba(fg_r, fg_g, fg_b, 0.92);
        cr.set_line_width(2.0);
        cr.move_to(progress_x.floor(), 2.0);
        cr.line_to(progress_x.floor(), height - 2.0);
        let _ = cr.stroke();
    });

    let motion = gtk::EventControllerMotion::new();
    {
        let hover = hover.clone();
        let area = area.clone();
        motion.connect_motion(move |_, x, _| {
            let width = f64::from(area.width());
            if width <= 0.0 {
                return;
            }
            let fraction = (x / width).clamp(0.0, 1.0);
            let repaint = {
                let mut current = hover.borrow_mut();
                let changed = current.is_none_or(|prev| (prev - fraction).abs() > 0.002);
                *current = Some(fraction);
                changed
            };
            if repaint {
                area.queue_draw();
            }
        });
    }
    {
        let hover = hover.clone();
        let area = area.clone();
        motion.connect_leave(move |_| {
            if hover.borrow_mut().take().is_some() {
                area.queue_draw();
            }
        });
    }
    area.add_controller(motion);

    let click = gtk::GestureClick::new();
    {
        let state = state.clone();
        let area = area.clone();
        click.connect_pressed(move |_, _, x, _| {
            seek_waveform(&state, &area, x);
        });
    }
    area.add_controller(click);

    let drag = gtk::GestureDrag::new();
    let drag_origin = Rc::new(RefCell::new(0.0));
    {
        let drag_origin = drag_origin.clone();
        drag.connect_drag_begin(move |_, x, _| {
            *drag_origin.borrow_mut() = x;
        });
    }
    {
        let state = state.clone();
        let area = area.clone();
        drag.connect_drag_update(move |_, offset_x, _| {
            seek_waveform(&state, &area, *drag_origin.borrow() + offset_x);
        });
    }
    area.add_controller(drag);

    area
}

//! The search panel: search every configured location by name, optionally
//! inside files, with progressive results.
//!
//! The panel replaces the file list while it is open. Typing starts a search
//! after a short pause; results appear as they are found and can be opened,
//! shown in their folder, or saved as a smart folder. All searching happens on
//! worker threads (see `folio_core::search::engine`) and is cancelled when the
//! text changes or the panel closes.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use folio_core::search::{
    MatchMode, Outcome, SavedSearch, SearchError, SearchRequest, SearchSettings, Update,
    engine::Hit, engine::run, query::flags,
};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Selectable, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};

use super::{
    Browser, Job,
    phase2::{settings_section_title, settings_subsection_title},
    projection::{bytes, timestamp},
};
use crate::{
    app_state::AppState,
    search_service::{self, Phase, SearchService},
};

actions!(
    folio,
    [
        SearchEverywhere,
        SearchPrevious,
        SearchNext,
        SearchOpenResult,
        SearchShowInFolder,
    ]
);

/// The pause after the last keystroke before a search starts.
const TYPING_PAUSE: Duration = Duration::from_millis(120);
const RESULT_LIMIT: usize = 500;

pub(super) fn bind_keys(cx: &mut App) {
    let mac = cfg!(target_os = "macos");
    let panel = Some("FolioSearch");
    cx.bind_keys([
        KeyBinding::new(
            if mac { "cmd-alt-f" } else { "ctrl-e" },
            SearchEverywhere,
            Some("Folio"),
        ),
        KeyBinding::new("up", SearchPrevious, panel),
        KeyBinding::new("down", SearchNext, panel),
        KeyBinding::new("alt-enter", SearchShowInFolder, panel),
        KeyBinding::new(
            if mac { "cmd-enter" } else { "ctrl-enter" },
            SearchShowInFolder,
            panel,
        ),
    ]);
}

enum Message {
    Update(Update),
    Finished(Result<Outcome, SearchError>),
}

pub(super) struct SearchPanel {
    input: Entity<InputState>,
    mode: MatchMode,
    contents: bool,
    /// Only the folder being browsed, not every location.
    this_folder_only: bool,
    hits: Vec<Hit>,
    cursor: Option<usize>,
    scroll: UniformListScrollHandle,
    stage: String,
    notes: Vec<String>,
    error: Option<String>,
    running: bool,
    job: Option<Job>,
    /// The name field shown while saving the search.
    save_name: Option<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
}

impl SearchPanel {
    pub(super) fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    #[cfg(test)]
    pub(super) fn result_names(&self) -> Vec<String> {
        self.hits.iter().map(|hit| hit.name.clone()).collect()
    }

    #[cfg(test)]
    pub(super) fn is_running(&self) -> bool {
        self.running
    }

    #[cfg(test)]
    pub(super) fn notes(&self) -> &[String] {
        &self.notes
    }
}

impl Browser {
    /// Show the panel and focus its field. With `preset` (a saved search) the
    /// panel is filled in and searches at once.
    pub(super) fn open_search(
        &mut self,
        preset: Option<SavedSearch>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search.is_none() {
            let default_mode = AppState::get(cx)
                .map(|state| state.settings.search.default_mode)
                .unwrap_or_default();
            let contents =
                AppState::get(cx).is_some_and(|state| state.settings.search.search_contents);
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Search by name. Try ext:pdf, kind:image, min:10mb, after:7d")
            });
            let subscription =
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change => this.schedule_search(cx),
                        InputEvent::PressEnter { .. } => this.open_search_result(window, cx),
                        _ => {}
                    }
                });
            self.search = Some(SearchPanel {
                input,
                mode: default_mode,
                contents,
                this_folder_only: false,
                hits: Vec::new(),
                cursor: None,
                scroll: UniformListScrollHandle::default(),
                stage: String::new(),
                notes: Vec::new(),
                error: None,
                running: false,
                job: None,
                save_name: None,
                _subscriptions: vec![subscription],
            });
        }
        if let Some(saved) = preset {
            let input = {
                let Some(panel) = self.search.as_mut() else {
                    return;
                };
                panel.mode = saved.mode;
                panel.contents = saved.content;
                panel.this_folder_only = saved.scope.is_some();
                panel.input.clone()
            };
            input.update(cx, |field, cx| field.set_value(saved.text, window, cx));
            self.schedule_search(cx);
        }
        if let Some(panel) = &self.search {
            panel.input.update(cx, |field, cx| {
                field.focus(window, cx);
                field.select_all(window, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    /// Search again for the text now in the field, after a short pause.
    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        let current_folder = self.path().to_owned();
        let Some(panel) = self.search.as_mut() else {
            return;
        };
        // Dropping the previous job cancels it.
        panel.job = None;
        panel.error = None;
        let text = panel.text(cx);
        if text.trim().is_empty() {
            panel.hits.clear();
            panel.cursor = None;
            panel.notes.clear();
            panel.stage.clear();
            panel.running = false;
            cx.notify();
            return;
        }
        let request = SearchRequest {
            text,
            mode: panel.mode,
            content: panel.contents,
            favored: Some(current_folder.clone()),
            limit: RESULT_LIMIT,
            now: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs() as i64),
        };
        let scope = panel.this_folder_only.then_some(current_folder);
        let context = SearchService::context(cx);
        let native_can_match = request.mode == MatchMode::Contains;
        let plan = search_service::plan_for(&context, scope.as_deref(), native_can_match);
        panel.running = true;
        panel.stage = "Searching…".into();

        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            let (sender, receiver) = async_channel::unbounded();
            let worker = cx.background_spawn(async move {
                let finished = {
                    let sender = sender.clone();
                    run(
                        &request,
                        &plan,
                        &context.store,
                        &context.options,
                        &|| flag.load(Ordering::Relaxed),
                        &mut |update| {
                            let _ = sender.try_send(Message::Update(update));
                        },
                    )
                };
                let _ = sender.try_send(Message::Finished(finished));
            });
            while let Ok(first) = receiver.recv().await {
                // Several updates may have queued while the view was busy.
                // Only the newest one matters, but the final result must
                // still follow it.
                let mut latest_update = None;
                let mut finished = None;
                let mut next = Some(first);
                while let Some(message) = next.take().or_else(|| receiver.try_recv().ok()) {
                    match message {
                        Message::Update(update) => latest_update = Some(update),
                        Message::Finished(result) => {
                            finished = Some(result);
                            break;
                        }
                    }
                }
                let done = finished.is_some();
                let applied = this.update(cx, |this, cx| {
                    if let Some(update) = latest_update {
                        this.apply_search_message(Message::Update(update), cx);
                    }
                    if let Some(result) = finished {
                        this.apply_search_message(Message::Finished(result), cx);
                    }
                });
                if applied.is_err() || done {
                    break;
                }
            }
            drop(worker);
        });
        panel.job = Some(Job {
            _task: task,
            cancelled,
        });
        cx.notify();
    }

    fn apply_search_message(&mut self, message: Message, cx: &mut Context<Self>) {
        let Some(panel) = self.search.as_mut() else {
            return;
        };
        match message {
            Message::Update(update) => {
                // Keep the highlighted result while results rearrange.
                let selected = panel
                    .cursor
                    .and_then(|position| panel.hits.get(position))
                    .map(|hit| hit.path.clone());
                panel.hits = update.hits;
                panel.cursor = selected
                    .and_then(|path| panel.hits.iter().position(|hit| hit.path == path))
                    .or(if panel.hits.is_empty() { None } else { Some(0) });
                panel.stage = update.stage;
                panel.running = !update.finished;
            }
            Message::Finished(Ok(outcome)) => {
                panel.running = false;
                panel.notes = outcome.notes;
                panel.stage = String::new();
            }
            Message::Finished(Err(SearchError::Cancelled)) => {}
            Message::Finished(Err(error)) => {
                panel.running = false;
                panel.error = Some(error.to_string());
                panel.hits.clear();
                panel.cursor = None;
            }
        }
        cx.notify();
    }

    fn set_search_mode(&mut self, mode: MatchMode, cx: &mut Context<Self>) {
        if let Some(panel) = self.search.as_mut() {
            panel.mode = mode;
        }
        self.schedule_search(cx);
    }

    fn move_search_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(panel) = self.search.as_mut() else {
            return;
        };
        let Some(last) = panel.hits.len().checked_sub(1) else {
            return;
        };
        let next = match panel.cursor {
            Some(current) => current.saturating_add_signed(delta).min(last),
            None if delta < 0 => last,
            None => 0,
        };
        panel.cursor = Some(next);
        panel.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn current_hit(&self) -> Option<Hit> {
        let panel = self.search.as_ref()?;
        panel.hits.get(panel.cursor.or(Some(0))?).cloned()
    }

    /// Open the highlighted result: a folder is entered, a file is opened by
    /// the system. Opening is the user's explicit request, so an online-only
    /// file is downloaded by its provider at this point and not before.
    pub(super) fn open_search_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.current_hit() else {
            return;
        };
        if hit.flags & flags::FOLDER != 0 && hit.flags & flags::LINK == 0 {
            self.close_search(window, cx);
            self.open_folder(hit.path, window, cx);
        } else {
            AppState::record_recent(hit.path.clone(), false, cx);
            if hit.flags & flags::ONLINE_ONLY != 0 {
                self.notice = Some(format!(
                    "Opening “{}” downloads it from the cloud first.",
                    hit.name
                ));
            }
            cx.open_with_system(&hit.path);
            cx.notify();
        }
    }

    fn show_search_result_in_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.current_hit() else {
            return;
        };
        let Some(parent) = hit.path.parent().map(Path::to_owned) else {
            return;
        };
        let name: OsString = hit.path.file_name().unwrap_or_default().to_owned();
        self.close_search(window, cx);
        self.reselect = Some(name);
        self.visit(parent, window, cx);
    }

    fn begin_saving_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.search.as_mut() else {
            return;
        };
        if panel.text(cx).trim().is_empty() {
            return;
        }
        let suggestion = panel.text(cx).trim().to_owned();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name for this search"));
        name.update(cx, |field, cx| {
            field.set_value(suggestion, window, cx);
            field.focus(window, cx);
            field.select_all(window, cx);
        });
        let subscription =
            cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.finish_saving_search(window, cx);
                }
            });
        panel.save_name = Some(name);
        panel._subscriptions.push(subscription);
        cx.notify();
    }

    fn finish_saving_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.search.as_mut() else {
            return;
        };
        let Some(name_field) = panel.save_name.take() else {
            return;
        };
        let search = SavedSearch {
            name: name_field.read(cx).value().to_string(),
            text: panel.text(cx),
            mode: panel.mode,
            content: panel.contents,
            scope: panel
                .this_folder_only
                .then(|| self.history.path().to_owned()),
        };
        let saved =
            AppState::update(cx, |state| state.saved_searches.save(search)).unwrap_or(false);
        if saved {
            AppState::save_searches(cx);
            self.notice = Some("Search saved. Find it under Smart folders in the sidebar.".into());
        } else {
            self.notice = Some("Enter a name to save this search.".into());
        }
        if let Some(panel) = &self.search {
            panel.input.update(cx, |field, cx| field.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn search_actions(
        &self,
        panel: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        panel
            .on_action(cx.listener(|this, _: &SearchEverywhere, window, cx| {
                this.open_search(None, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SearchPrevious, _, cx| this.move_search_cursor(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &SearchNext, _, cx| this.move_search_cursor(1, cx)))
            .on_action(cx.listener(|this, _: &SearchOpenResult, window, cx| {
                this.open_search_result(window, cx)
            }))
            .on_action(cx.listener(|this, _: &SearchShowInFolder, window, cx| {
                this.show_search_result_in_folder(window, cx)
            }))
    }

    /// The panel that replaces the file list while searching.
    pub(super) fn search_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.search.as_ref()?;
        let theme = cx.theme();
        let status = SearchService::status(cx);
        let mode = panel.mode;
        let mode_button = |id: &'static str, value: MatchMode, cx: &Context<Self>| {
            Button::new(id)
                .small()
                .outline()
                .label(value.label())
                .selected(mode == value)
                .on_click(cx.listener(move |this, _, _, cx| this.set_search_mode(value, cx)))
        };
        let header = v_flex()
            .w_full()
            .flex_shrink_0()
            .gap_2()
            .p_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&panel.input)
                                .id("search-input")
                                .small()
                                .cleanable(true)
                                .prefix(Icon::new(IconName::Search).small())
                                .aria_label("Search"),
                        ),
                    )
                    .child(
                        Button::new("search-save")
                            .small()
                            .ghost()
                            .icon(Icon::new(IconName::Star))
                            .label("Save search")
                            .disabled(panel.text(cx).trim().is_empty())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.begin_saving_search(window, cx)
                            })),
                    )
                    .child(
                        Button::new("search-close")
                            .small()
                            .ghost()
                            .icon(Icon::new(IconName::Close))
                            .accessibility_label("Close search")
                            .tooltip("Close search")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_search(window, cx)),
                            ),
                    ),
            )
            .when_some(panel.save_name.as_ref(), |header, name| {
                header.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(name).id("search-name").small()),
                        )
                        .child(
                            Button::new("search-save-confirm")
                                .small()
                                .primary()
                                .label("Save")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.finish_saving_search(window, cx)
                                })),
                        )
                        .child(
                            Button::new("search-save-cancel")
                                .small()
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(panel) = this.search.as_mut() {
                                        panel.save_name = None;
                                    }
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(mode_button("search-mode-contains", MatchMode::Contains, cx))
                            .child(mode_button("search-mode-fuzzy", MatchMode::Fuzzy, cx))
                            .child(mode_button("search-mode-regex", MatchMode::Regex, cx)),
                    )
                    .child(
                        Checkbox::new("search-contents")
                            .small()
                            .label("Search inside files")
                            .checked(panel.contents)
                            .on_change(cx.listener(|this, _, _, cx| {
                                if let Some(panel) = this.search.as_mut() {
                                    panel.contents = !panel.contents;
                                }
                                this.schedule_search(cx);
                            })),
                    )
                    .child(
                        Checkbox::new("search-this-folder")
                            .small()
                            .label("Only this folder")
                            .checked(panel.this_folder_only)
                            .on_change(cx.listener(|this, _, _, cx| {
                                if let Some(panel) = this.search.as_mut() {
                                    panel.this_folder_only = !panel.this_folder_only;
                                }
                                this.schedule_search(cx);
                            })),
                    ),
            );

        let count = panel.hits.len();
        let muted = theme.muted_foreground;
        let headline = if let Some(error) = &panel.error {
            error.clone()
        } else if panel.running && !panel.stage.is_empty() {
            if count == 0 {
                panel.stage.clone()
            } else {
                format!("{count} results · {}", panel.stage)
            }
        } else if panel.text(cx).trim().is_empty() {
            format!("Searching {}", scope_description(&status))
        } else if count == 0 {
            "No results.".into()
        } else if count >= RESULT_LIMIT {
            format!("First {RESULT_LIMIT} results. Add words or filters to narrow the search.")
        } else if count == 1 {
            "1 result".into()
        } else {
            format!("{count} results")
        };
        let status_line = v_flex()
            .w_full()
            .flex_shrink_0()
            .px_3()
            .py_1p5()
            .gap_0p5()
            .child(
                div()
                    .id("search-status")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(headline.clone())
                    .text_xs()
                    .text_color(if panel.error.is_some() {
                        theme.danger
                    } else {
                        muted
                    })
                    .child(headline),
            )
            .children(
                panel
                    .notes
                    .iter()
                    .map(|note| div().text_xs().text_color(muted).child(note.clone())),
            )
            .when(status.phase == Phase::Scanning, |column| {
                column.child(div().text_xs().text_color(muted).child(format!(
                    "The index is still being built: {} Results may be incomplete.",
                    status.summary()
                )))
            });

        let results: AnyElement = if panel.hits.is_empty() {
            div().flex_1().into_any_element()
        } else {
            uniform_list(
                "search-rows",
                panel.hits.len(),
                cx.processor(|this, visible: std::ops::Range<usize>, _window, cx| {
                    visible
                        .filter_map(|position| this.search_row(position, cx))
                        .collect()
                }),
            )
            .track_scroll(&panel.scroll)
            // The results area is a plain block, not a flex container, so a
            // `flex_1` list inside it has no height and draws no rows. Filling
            // the area gives the list a definite viewport, like the file list.
            .size_full()
            .into_any_element()
        };

        Some(
            v_flex()
                .id("search-panel")
                .key_context("FolioSearch")
                .flex_1()
                .min_w_0()
                .h_full()
                .child(header)
                .child(status_line)
                .child(
                    div()
                        .id("search-results")
                        .test_support()
                        .role(Role::ListBox)
                        .aria_label("Search results")
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(results)
                        .vertical_scrollbar(&panel.scroll),
                )
                .into_any_element(),
        )
    }

    fn search_row(&self, position: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.search.as_ref()?;
        let hit = panel.hits.get(position)?;
        let selected = panel.cursor == Some(position);
        let theme = cx.theme();
        let tint = if selected {
            theme.primary_foreground
        } else {
            theme.muted_foreground
        };
        let folder = hit.flags & flags::FOLDER != 0;
        let icon = if hit.flags & flags::LINK != 0 {
            IconName::Link
        } else if folder {
            IconName::Folder
        } else {
            IconName::File
        };
        let location = hit
            .path
            .parent()
            .map(|parent| parent.display().to_string())
            .unwrap_or_default();
        let detail = hit
            .snippet
            .as_ref()
            .map(|snippet| format!("line {}: {}", snippet.line, snippet.text))
            .unwrap_or_else(|| location.clone());
        let modified = UNIX_EPOCH + Duration::from_secs(hit.modified.max(0) as u64);
        let online_only = hit.flags & flags::ONLINE_ONLY != 0;
        let path = hit.path.clone();
        let name = SharedString::from(hit.name.clone());
        Some(
            h_flex()
                .id(SharedString::from(format!("hit-{}", path.display())))
                .test_support()
                .role(Role::ListBoxOption)
                .aria_label(name.clone())
                .aria_selected(selected)
                .w_full()
                .h(rems(3.))
                .px_3()
                .gap_2()
                .items_center()
                .text_sm()
                .when(selected, |row| {
                    row.bg(theme.primary).text_color(theme.primary_foreground)
                })
                .when(!selected, |row| {
                    let hover = theme.muted;
                    row.hover(move |row| row.bg(hover))
                })
                .child(Icon::new(icon).small().text_color(tint))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(name))
                        .child(div().truncate().text_xs().text_color(tint).child(detail)),
                )
                .when(online_only, |row| {
                    row.child(
                        h_flex()
                            .gap_1()
                            .text_xs()
                            .text_color(tint)
                            .child(Icon::new(IconName::Cloud).xsmall())
                            .child("Online only"),
                    )
                })
                .when(!folder, |row| {
                    row.child(
                        div()
                            .w_20()
                            .text_right()
                            .text_xs()
                            .text_color(tint)
                            .child(bytes(hit.size)),
                    )
                })
                .child(
                    div()
                        .w_40()
                        .text_right()
                        .text_xs()
                        .text_color(tint)
                        .child(timestamp(modified)),
                )
                .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                    let Some(panel) = this.search.as_mut() else {
                        return;
                    };
                    let Some(index) = panel.hits.iter().position(|hit| hit.path == path) else {
                        return;
                    };
                    panel.cursor = Some(index);
                    if click.click_count() == 2 {
                        this.open_search_result(window, cx);
                    }
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// Smart folders: saved searches listed in the sidebar.
    pub(super) fn smart_folders(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(state) = AppState::get(cx) else {
            return Vec::new();
        };
        let searches = state.saved_searches.searches().to_vec();
        searches
            .into_iter()
            .map(|search| {
                let name = search.name.clone();
                let removal = search.name.clone();
                let id = SharedString::from(format!("smart-{}", search.name));
                h_flex()
                    .w_full()
                    .child(
                        Button::new(id.clone())
                            .ghost()
                            .xsmall()
                            .flex_1()
                            .min_w_0()
                            .justify_start()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .w_full()
                                    .child(Icon::new(IconName::FolderSearch).xsmall())
                                    .child(div().flex_1().min_w_0().truncate().child(name)),
                            )
                            .tooltip(SharedString::from(search.text.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_search(Some(search.clone()), window, cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("{id}-remove")))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Close))
                            .accessibility_label(format!("Remove smart folder {removal}"))
                            .tooltip("Remove")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                AppState::update(cx, |state| state.saved_searches.remove(&removal));
                                AppState::save_searches(cx);
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            })
            .collect()
    }
}

/// The text fields of the search section of the settings.
pub(super) struct SettingsInputs {
    location: Entity<InputState>,
    location_note: Option<&'static str>,
    location_check: Option<Task<()>>,
    exclusion: Entity<InputState>,
}

impl SettingsInputs {
    pub(super) fn cancel_location_check(&mut self) {
        self.location_check = None;
        self.location_note = None;
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<Browser>) -> (Self, Vec<Subscription>) {
        let location = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Folder to search, for example D:\\Projects")
        });
        let exclusion =
            cx.new(|cx| InputState::new(window, cx).placeholder("Name, *.tmp or folder path"));
        let subscriptions = vec![
            cx.subscribe_in(
                &location,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.add_search_location(window, cx),
                    InputEvent::Change => {
                        this.search_inputs.cancel_location_check();
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &exclusion,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.add_search_exclusion(window, cx);
                    }
                },
            ),
        ];
        (
            Self {
                location,
                location_note: None,
                location_check: None,
                exclusion,
            },
            subscriptions,
        )
    }
}

impl Browser {
    /// Add the folder typed in the settings to the search locations.
    pub(super) fn add_search_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .search_inputs
            .location
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if text.is_empty() {
            return;
        }
        let path = PathBuf::from(&text);
        // A network folder can take seconds to answer. Editing the input
        // drops the pending task so a late answer cannot clear newer text.
        let check = cx
            .background_spawn(async move { (path.is_absolute() && path.is_dir()).then_some(path) });
        self.search_inputs.location_note = Some("Checking folder…");
        self.search_inputs.location_check = Some(cx.spawn_in(window, async move |this, cx| {
            let folder = check.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.phase2.settings_open {
                    this.search_inputs.location_note = None;
                    return;
                }
                let Some(path) = folder else {
                    this.search_inputs.location_note =
                        Some("Enter the full path to an accessible folder.");
                    cx.notify();
                    return;
                };
                let message = AppState::update(cx, |state| {
                    let settings = &mut state.settings.search;
                    if settings
                        .effective_locations(Some(&this.home))
                        .iter()
                        .any(|root| path.starts_with(root))
                    {
                        return Some("This folder is already included in your search locations.");
                    }
                    settings.add_location(path.clone(), Some(&this.home));
                    (!settings.locations.contains(&path))
                        .then_some("Remove a location before adding another.")
                })
                .flatten();
                if message.is_some() {
                    this.search_inputs.location_note = message;
                    cx.notify();
                    return;
                }
                this.search_inputs.location_note = None;
                this.search_inputs
                    .location
                    .update(cx, |field, cx| field.set_value("", window, cx));
                this.search_settings_changed(cx);
            });
        }));
        cx.notify();
    }

    pub(super) fn add_search_exclusion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .search_inputs
            .exclusion
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if text.is_empty() {
            return;
        }
        AppState::update(cx, |state| state.settings.search.add_exclusion(&text));
        self.search_inputs
            .exclusion
            .update(cx, |field, cx| field.set_value("", window, cx));
        self.search_settings_changed(cx);
    }

    /// Save the search settings and bring the index in line with them.
    pub(super) fn search_settings_changed(&mut self, cx: &mut Context<Self>) {
        AppState::save_settings(cx);
        SearchService::configure(cx);
        cx.notify();
    }

    /// The "Search and indexing" part of the settings. Like the rest of the
    /// settings it is assembled from small functions that each return an
    /// `AnyElement`, which keeps the stack frame of each one small in debug
    /// builds (see `settings_overlay`).
    pub(super) fn search_settings_section(&self, cx: &Context<Self>) -> AnyElement {
        let settings = AppState::get(cx)
            .map(|state| state.settings.search.clone())
            .unwrap_or_default();
        let status = SearchService::status(cx);
        let paused = SearchService::is_paused(cx);
        let locations = settings.effective_locations(Some(&self.home));

        v_flex()
            .id("search-settings")
            .gap_1p5()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(settings_section_title("Search and indexing"))
            .child(Self::search_toggles(&settings, cx))
            .child(Self::index_status_lines(&status, cx))
            .child(Self::index_buttons(paused, cx))
            .child(self.search_locations(&locations, &status, cx))
            .child(self.search_exclusions(&settings.exclusions, cx))
            .into_any_element()
    }

    fn search_toggles(settings: &SearchSettings, cx: &Context<Self>) -> AnyElement {
        let toggle = |id: &'static str,
                      label: &'static str,
                      checked: bool,
                      change: fn(&mut SearchSettings)| {
            Checkbox::new(id)
                .small()
                .label(label)
                .checked(checked)
                .on_change(cx.listener(move |this, _, _, cx| {
                    AppState::update(cx, |state| change(&mut state.settings.search));
                    this.search_settings_changed(cx);
                }))
        };
        v_flex()
            .gap_1p5()
            .child(toggle(
                "set-indexing",
                "Keep a filename index up to date in the background",
                settings.indexing,
                |search| search.indexing = !search.indexing,
            ))
            .child(toggle(
                "set-system-search",
                "Use Windows Search or Spotlight where they cover a location",
                settings.use_system_search,
                |search| search.use_system_search = !search.use_system_search,
            ))
            .child(toggle(
                "set-index-hidden",
                "Include hidden files",
                settings.include_hidden,
                |search| search.include_hidden = !search.include_hidden,
            ))
            .child(toggle(
                "set-search-contents",
                "Search inside files by default",
                settings.search_contents,
                |search| search.search_contents = !search.search_contents,
            ))
            .into_any_element()
    }

    fn index_status_lines(status: &search_service::IndexStatus, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        v_flex()
            .gap_1p5()
            .child(
                div()
                    .id("index-status")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(status.summary())
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(status.summary()),
            )
            .children(status.notes.iter().map(|note| {
                div()
                    .text_xs()
                    .text_color(theme.warning)
                    .child(note.clone())
            }))
            .into_any_element()
    }

    fn index_buttons(paused: bool, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .gap_2()
            .child(
                Button::new("index-pause")
                    .outline()
                    .xsmall()
                    .label(if paused {
                        "Resume indexing"
                    } else {
                        "Pause indexing"
                    })
                    .on_click(cx.listener(move |_, _, _, cx| {
                        SearchService::set_paused(!paused, cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("index-rebuild")
                    .outline()
                    .xsmall()
                    .label("Rebuild index")
                    .tooltip("Forget the index and read every location again")
                    .on_click(cx.listener(|_, _, _, cx| {
                        SearchService::rebuild(cx);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    /// The searched locations, with a field to add another.
    fn search_locations(
        &self,
        locations: &[PathBuf],
        status: &search_service::IndexStatus,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut list = v_flex().gap_1();
        for location in locations {
            list = list.child(self.search_location_row(
                location,
                status.system.contains(location),
                cx,
            ));
        }
        if locations.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("No locations. Searches cover the folder you are browsing."),
            );
        }
        v_flex()
            .gap_1p5()
            .child(settings_subsection_title("Locations"))
            .child(list)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.search_inputs.location)
                                .id("search-location-input")
                                .xsmall()
                                .aria_label("Add a search location"),
                        ),
                    )
                    .child(
                        Button::new("search-add-location")
                            .outline()
                            .xsmall()
                            .label("Add")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_search_location(window, cx)
                            })),
                    ),
            )
            .when_some(self.search_inputs.location_note, |column, note| {
                column.child(
                    div()
                        .id("search-location-note")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(note)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(note),
                )
            })
            .into_any_element()
    }

    fn search_location_row(
        &self,
        location: &Path,
        covered_by_system: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let removed = location.to_owned();
        let home = self.home.clone();
        h_flex()
            .gap_2()
            .items_center()
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(location.display().to_string()),
            )
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(if covered_by_system {
                        "system search"
                    } else {
                        "Folio index"
                    }),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "search-remove-{}",
                    location.display()
                )))
                .ghost()
                .xsmall()
                .icon(Icon::new(IconName::Close))
                .accessibility_label(format!("Stop searching {}", location.display()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    AppState::update(cx, |state| {
                        state.settings.search.remove_location(&removed, Some(&home))
                    });
                    this.search_settings_changed(cx);
                })),
            )
            .into_any_element()
    }

    /// The names and paths that are never searched, with a field to add one.
    fn search_exclusions(&self, exclusions: &[String], cx: &Context<Self>) -> AnyElement {
        let mut chips = h_flex().gap_1().flex_wrap();
        for entry in exclusions {
            chips = chips.child(Self::search_exclusion_chip(entry, cx));
        }
        v_flex()
            .gap_1p5()
            .child(settings_subsection_title("Never index"))
            .child(chips)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.search_inputs.exclusion)
                                .id("search-exclusion-input")
                                .xsmall()
                                .aria_label("Add an exclusion"),
                        ),
                    )
                    .child(
                        Button::new("search-add-exclusion")
                            .outline()
                            .xsmall()
                            .label("Add")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_search_exclusion(window, cx)
                            })),
                    )
                    .child(
                        Button::new("search-reset-exclusions")
                            .ghost()
                            .xsmall()
                            .label("Reset")
                            .on_click(cx.listener(|this, _, _, cx| {
                                AppState::update(cx, |state| {
                                    state.settings.search.reset_exclusions()
                                });
                                this.search_settings_changed(cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn search_exclusion_chip(entry: &str, cx: &Context<Self>) -> Button {
        let removed = entry.to_owned();
        Button::new(SharedString::from(format!("search-exclusion-{entry}")))
            .outline()
            .xsmall()
            .label(entry.to_owned())
            .icon(Icon::new(IconName::Close))
            .tooltip("Remove this exclusion")
            .on_click(cx.listener(move |this, _, _, cx| {
                AppState::update(cx, |state| state.settings.search.remove_exclusion(&removed));
                this.search_settings_changed(cx);
            }))
    }
}

/// "everything under Home, and the system index" in words.
fn scope_description(status: &search_service::IndexStatus) -> String {
    let mut places: Vec<String> = status
        .indexed
        .iter()
        .chain(status.system.iter())
        .map(|path| path.display().to_string())
        .collect();
    places.sort();
    match places.len() {
        0 => "the folder you are browsing.".into(),
        1 => format!("{}.", places[0]),
        count => format!("{count} locations."),
    }
}

/// The names of results, for tests that check what the panel shows.
#[cfg(test)]
pub(super) fn visible_names(browser: &Browser) -> Vec<String> {
    browser
        .search
        .as_ref()
        .map(SearchPanel::result_names)
        .unwrap_or_default()
}

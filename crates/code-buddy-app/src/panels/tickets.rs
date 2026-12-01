use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use code_buddy_core::{
    CockpitController, DispatchPlan, DispatchRequest, GroupedTicket, GroupedTickets, HostId,
    HostKind, RepoSlug, ThemeColors, TicketFilter, TicketId, TicketRecord, TicketSource,
    TicketsConfig, group_tickets, merge_watched_repos, plan_worktree_dispatch,
};
use gpui::{Context, MouseButton, SharedString, Task, div, prelude::*, px, rgb};

use crate::cockpit_shell::CockpitShell;
use crate::gh_tickets::GhTicketSource;
use crate::panels::status_color;
use crate::theme;

/// Supported preset coding agent CLIs offered in the Enter-to-go Dispatch launcher.
const DISPATCH_AGENT_PRESETS: [&str; 4] = ["agy", "claude", "codex", "zsh"];

/// Diameter in logical pixels of section accent dots and linked-Session status indicators in the Tickets Panel (6 px balances `text_xs` headers).
const TICKET_STATUS_DOT_PX: f32 = 6.0;

/// Active pre-filled state of the Enter-to-go worktree Dispatch launcher.
#[derive(Debug, Clone)]
pub(crate) struct DispatchLauncherState {
    /// Target GitHub Issue being dispatched into a new worktree and Session.
    pub ticket: TicketRecord,
    /// Target Host selected in the launcher's Host selector pills.
    pub selected_host_id: HostId,
    /// Coding agent CLI command (preset or custom) selected for the spawned Session.
    pub selected_agent: String,
    /// Resolved checkout root path for `ticket.repository` on `selected_host_id`, or `None` if unconfigured.
    pub repo_root: Option<String>,
    /// Precomputed worktree/branch `DispatchPlan` preview, or the validation reason blocking launch.
    pub cached_preview: Result<DispatchPlan, String>,
    /// `true` while background worktree creation is running so duplicate Enter presses are ignored.
    pub launching: bool,
    /// Inline launch error returned by worktree creation or Session spawning.
    pub error: Option<String>,
}

impl DispatchLauncherState {
    /// Builds a launcher state with a precomputed `DispatchPlan` preview.
    pub(crate) fn new(
        ticket: TicketRecord,
        selected_host_id: HostId,
        selected_agent: String,
        repo_root: Option<String>,
    ) -> Self {
        let cached_preview = compute_preview(
            &ticket,
            &selected_host_id,
            &selected_agent,
            repo_root.as_deref(),
        );
        Self {
            ticket,
            selected_host_id,
            selected_agent,
            repo_root,
            cached_preview,
            launching: false,
            error: None,
        }
    }

    /// Recomputes the cached `DispatchPlan` preview after changing Host, Agent, or repo root.
    pub(crate) fn recompute_preview(&mut self) {
        self.cached_preview = compute_preview(
            &self.ticket,
            &self.selected_host_id,
            &self.selected_agent,
            self.repo_root.as_deref(),
        );
    }
}

/// Computes a `DispatchPlan` preview for the launcher, returning an actionable config error if `repo_root` is missing.
fn compute_preview(
    ticket: &TicketRecord,
    host_id: &HostId,
    agent_command: &str,
    repo_root: Option<&str>,
) -> Result<DispatchPlan, String> {
    let Some(repo_root) = repo_root else {
        return Err(format!(
            "No checkout path known for {} on {}. Add it under [repos] in ~/.config/code-buddy/config.toml.",
            ticket.repository, host_id
        ));
    };
    plan_worktree_dispatch(&DispatchRequest {
        ticket: ticket.clone(),
        repo_root: repo_root.to_string(),
        host_id: host_id.clone(),
        agent_command: agent_command.to_string(),
    })
    .map_err(|err| err.to_string())
}

/// UI and background-sync state for the collapsible right-hand Tickets Panel.
pub(crate) struct TicketsPanelState {
    /// Ticket tracker adapter (`GhTicketSource` in production) used for background issue fetches and claims.
    pub source: Arc<dyn TicketSource>,
    /// Parsed `[tickets]` and `[repos]` configuration from `~/.config/code-buddy/config.toml`.
    pub config: TicketsConfig,
    /// Local filesystem checkout roots discovered from local Sessions, keyed by `RepoSlug`.
    pub local_discovered_repo_paths: BTreeMap<RepoSlug, String>,
    /// Repositories discovered across local Sessions, remote Hosts, or `[repos]` matching.
    pub discovered_repos: BTreeSet<RepoSlug>,
    /// Cache mapping `(host_id, normalized_working_dir)` to discovered `RepoSlug` (or `None`).
    pub dir_repo_cache: HashMap<(HostId, String), Option<RepoSlug>>,
    /// Repositories whose open Tickets have been successfully fetched at least once.
    pub fetched_repos: HashSet<RepoSlug>,
    /// Repositories with an active background `TicketSource::list_open` request.
    pub in_flight_repo_fetches: HashSet<RepoSlug>,
    /// Repositories currently covered by an in-flight `refresh_tickets` sweep.
    pub refreshing_repos: HashSet<RepoSlug>,
    /// Monotonic fetch generation per repo so slower background fetches never clobber newer records.
    pub repo_fetch_generations: HashMap<RepoSlug, u64>,
    /// Wrapping monotonic counter backing `repo_fetch_generations`.
    pub next_fetch_generation: u64,
    /// `(host_id, normalized_working_dir)` keys with an active background git/SSH probe.
    pub in_flight_dir_lookups: HashSet<(HostId, String)>,
    /// Resolved repository for the currently active Session, used when `filter` is `CurrentRepo`.
    pub current_repo: Option<RepoSlug>,
    /// Active Tickets Panel scope filter (`CurrentRepo` or `AllWatchedRepos`).
    pub filter: TicketFilter,
    /// Latest merged open Ticket records fetched across watched and discovered repositories.
    pub records: Vec<TicketRecord>,
    /// Cached grouped view rebuilt only when tickets, filter, `current_repo`, or Session links change.
    pub cached_grouped: GroupedTickets,
    /// `true` while a full `refresh_tickets` background sweep is executing.
    pub refresh_in_flight: bool,
    /// Derived loading indicator shown on the Sync button during refresh, auto-fetch, or active-Session lookup.
    pub loading: bool,
    /// Persistent error from parsing `~/.config/code-buddy/config.toml` (never wiped by refresh).
    pub config_error: Option<String>,
    /// Transient error from `gh` sync or claim operations.
    pub status_error: Option<String>,
    /// Open Enter-to-go Dispatch confirmation launcher, if the user clicked a Frontier Ticket.
    pub dispatch_launcher: Option<DispatchLauncherState>,
    /// Wrapping generation counter incremented on launch/cancel so cancelled worktree tasks are ignored on completion.
    pub dispatch_generation: u64,
    /// Owned GPUI task handle for the latest `refresh_tickets` run (replaced on manual re-sync).
    pub refresh_task: Option<Task<()>>,
    /// Owned GPUI task handle for the active worktree creation task (dropped on cancel).
    pub dispatch_task: Option<Task<()>>,
}

impl TicketsPanelState {
    /// Initializes panel state from parsed `config.toml` without running synchronous `git` calls on startup.
    pub(crate) fn new(config: TicketsConfig, config_error: Option<String>) -> Self {
        Self {
            source: Arc::new(GhTicketSource::new()),
            config,
            local_discovered_repo_paths: BTreeMap::new(),
            discovered_repos: BTreeSet::new(),
            dir_repo_cache: HashMap::new(),
            fetched_repos: HashSet::new(),
            in_flight_repo_fetches: HashSet::new(),
            refreshing_repos: HashSet::new(),
            repo_fetch_generations: HashMap::new(),
            next_fetch_generation: 0,
            in_flight_dir_lookups: HashSet::new(),
            current_repo: None,
            filter: TicketFilter::AllWatchedRepos,
            records: Vec::new(),
            cached_grouped: GroupedTickets::default(),
            refresh_in_flight: false,
            loading: false,
            config_error,
            status_error: None,
            dispatch_launcher: None,
            dispatch_generation: 0,
            refresh_task: None,
            dispatch_task: None,
        }
    }

    /// Allocates and records the next fetch generation for `repo` so older responses are ignored.
    pub(crate) fn bump_repo_fetch_generation(&mut self, repo: &RepoSlug) -> u64 {
        self.next_fetch_generation = self.next_fetch_generation.wrapping_add(1);
        let generation = self.next_fetch_generation;
        self.repo_fetch_generations.insert(repo.clone(), generation);
        generation
    }

    /// Recomputes `loading` from full refresh, per-repo auto-fetch, and active-session lookup state.
    pub(crate) fn update_loading_flag(&mut self, active_lookup_key: Option<&(HostId, String)>) {
        let active_lookup_in_flight =
            active_lookup_key.is_some_and(|key| self.in_flight_dir_lookups.contains(key));
        self.loading = self.refresh_in_flight
            || !self.in_flight_repo_fetches.is_empty()
            || (self.filter == TicketFilter::CurrentRepo
                && self.current_repo.is_none()
                && active_lookup_in_flight);
    }

    /// Returns whether the Enter-to-go Dispatch launcher is currently open.
    pub(crate) fn has_open_dispatch_launcher(&self) -> bool {
        self.dispatch_launcher.is_some()
    }

    /// Returns deduplicated watched repos from `config.toml` plus discovered local/remote Session repos.
    pub(crate) fn watched_repos(&self) -> Vec<RepoSlug> {
        let mut discovered: Vec<RepoSlug> = self
            .local_discovered_repo_paths
            .keys()
            .chain(self.discovered_repos.iter())
            .cloned()
            .collect();
        if let Some(current) = &self.current_repo {
            discovered.push(current.clone());
        }
        merge_watched_repos(&self.config.watched_repos, &discovered)
    }

    /// Resolves the checkout root path for `repo` on `host_kind`.
    ///
    /// Local Hosts prefer locally discovered checkout paths (falling back to `[repos]` config).
    /// Remote SSH Hosts strictly require `[repos]` config so local MacBook paths are never sent over SSH.
    pub(crate) fn resolve_repo_root_for_host(
        &self,
        repo: &RepoSlug,
        host_kind: Option<&HostKind>,
    ) -> Option<String> {
        match host_kind {
            Some(HostKind::Local) => self
                .local_discovered_repo_paths
                .get(repo)
                .or_else(|| self.config.repo_paths.get(repo))
                .cloned(),
            Some(HostKind::RemoteSsh { .. }) | None => self.config.repo_paths.get(repo).cloned(),
        }
    }

    /// Rebuilds the cached Frontier / Active / Blocked sections so 60 Hz renders stay allocation-free.
    pub(crate) fn rebuild_grouped(&mut self, controller: &CockpitController) {
        let linked = controller.linked_sessions_by_ticket();
        self.cached_grouped = group_tickets(
            &self.records,
            &linked,
            self.filter,
            self.current_repo.as_ref(),
        );
    }

    /// Opens the pre-filled Dispatch launcher for `ticket` using `config.toml` defaults,
    /// falling back to the first registered Host when `default_host` is not configured under `[hosts]`.
    pub(crate) fn open_dispatch_launcher(
        &mut self,
        ticket: TicketRecord,
        controller: &CockpitController,
    ) {
        let selected_host = controller
            .hosts()
            .iter()
            .find(|host| host.id == self.config.default_host)
            .or_else(|| controller.hosts().first());
        let selected_host_id =
            selected_host.map_or_else(|| self.config.default_host.clone(), |host| host.id.clone());
        let host_kind = selected_host.map(|host| &host.kind);
        let repo_root = self.resolve_repo_root_for_host(&ticket.repository, host_kind);
        self.dispatch_launcher = Some(DispatchLauncherState::new(
            ticket,
            selected_host_id,
            self.config.default_agent.clone(),
            repo_root,
        ));
    }

    /// Advances the dispatch generation counter and drops any in-flight dispatch task.
    pub(crate) fn cancel_dispatch(&mut self) {
        self.dispatch_generation = self.dispatch_generation.wrapping_add(1);
        self.dispatch_launcher = None;
        self.dispatch_task = None;
    }
}

/// Renders the live collapsible right-hand Tickets Panel (Frontier / Active / Blocked + Dispatch).
pub(crate) fn render_tickets_panel(
    controller: &CockpitController,
    state: &TicketsPanelState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let grouped = &state.cached_grouped;
    let watched_repos = state.watched_repos();
    let show_repo_badge = state.filter == TicketFilter::AllWatchedRepos || watched_repos.len() > 1;

    let current_repo_label = state.current_repo.as_ref().map_or_else(
        || "Current Repo".to_string(),
        |slug| slug.name().to_string(),
    );

    let mut content = div()
        .id("tickets-panel-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_2p5()
        .flex()
        .flex_col()
        .gap_3();

    if let Some(launcher) = &state.dispatch_launcher {
        content = content.child(render_dispatch_launcher(controller, launcher, colors, cx));
    }

    if let Some(config_err) = &state.config_error {
        content = content.child(render_error_banner(config_err, colors));
    }

    if let Some(status_err) = &state.status_error {
        content = content.child(render_error_banner(status_err, colors));
    }

    if watched_repos.is_empty() && !state.loading {
        content = content.child(
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child("No watched repositories yet"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_secondary))
                        .child("Open a GitHub repo Session or add watched_repos to ~/.config/code-buddy/config.toml."),
                ),
        );
    } else if grouped.total_count() == 0 && !state.loading {
        let empty_hint = if state.filter == TicketFilter::CurrentRepo
            && state.current_repo.is_none()
        {
            "No git repo detected for the active Session. Switch to All Repos to view watched repositories."
        } else {
            "Clean slate — no open GitHub Issues match this filter."
        };
        content = content.child(
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(colors.bg_surface))
                .border_1()
                .border_color(rgb(colors.border_subtle))
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(empty_hint),
        );
    } else {
        content = content
            .child(render_section(
                SectionDisplay {
                    title: "FRONTIER",
                    accent_color: colors.status_running,
                    show_repo_badge,
                    kind: SectionKind::Frontier,
                    colors,
                },
                &grouped.frontier,
                controller,
                cx,
            ))
            .child(render_section(
                SectionDisplay {
                    title: "ACTIVE",
                    accent_color: colors.border_accent,
                    show_repo_badge,
                    kind: SectionKind::Active,
                    colors,
                },
                &grouped.active,
                controller,
                cx,
            ))
            .child(render_section(
                SectionDisplay {
                    title: "BLOCKED",
                    accent_color: colors.status_attention,
                    show_repo_badge,
                    kind: SectionKind::Blocked,
                    colors,
                },
                &grouped.blocked,
                controller,
                cx,
            ));
    }

    div()
        .flex_shrink_0()
        .w(px(theme::TICKETS_PANEL_WIDTH_PX))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(colors.bg_panel))
        .border_l_1()
        .border_color(rgb(colors.border_subtle))
        .child(
            div()
                .flex_shrink_0()
                .h(px(theme::PANEL_HEADER_HEIGHT_PX))
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(colors.text_primary))
                                .child("Tickets"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child(format!("{}", grouped.total_count())),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .id("tickets-refresh-button")
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(rgb(colors.bg_surface))
                                .border_1()
                                .border_color(rgb(colors.border_subtle))
                                .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
                                .text_xs()
                                .text_color(rgb(colors.text_primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|shell, _, _window, cx| {
                                        shell.refresh_tickets(cx);
                                    }),
                                )
                                .child(if state.loading { "Sync…" } else { "↻ Sync" }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(colors.text_muted))
                                .child("⌘B"),
                        ),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .px_2p5()
                .py_2()
                .flex()
                .items_center()
                .gap_1p5()
                .border_b_1()
                .border_color(rgb(colors.border_subtle))
                .child(render_filter_pill(
                    colors,
                    "tickets-filter-current",
                    &current_repo_label,
                    state.filter == TicketFilter::CurrentRepo,
                    TicketFilter::CurrentRepo,
                    cx,
                ))
                .child(render_filter_pill(
                    colors,
                    "tickets-filter-all",
                    &format!("All Repos ({})", watched_repos.len()),
                    state.filter == TicketFilter::AllWatchedRepos,
                    TicketFilter::AllWatchedRepos,
                    cx,
                )),
        )
        .child(content)
}

/// Renders a bordered error banner inside the Tickets Panel for config or `gh` sync errors.
fn render_error_banner(message: &str, colors: ThemeColors) -> impl IntoElement {
    div()
        .p_2()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(rgb(colors.status_error))
        .text_xs()
        .text_color(rgb(colors.status_error))
        .child(message.to_string())
}

/// Renders a clickable filter pill (`Current Repo` or `All Repos`) that switches `CockpitShell`'s ticket scope.
fn render_filter_pill(
    colors: ThemeColors,
    id: &'static str,
    label: &str,
    selected: bool,
    target_filter: TicketFilter,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(if selected {
            rgb(colors.border_accent)
        } else {
            rgb(colors.border_subtle)
        })
        .bg(if selected {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_surface)
        })
        .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
        .text_xs()
        .text_color(if selected {
            rgb(colors.text_primary)
        } else {
            rgb(colors.text_secondary)
        })
        .truncate()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _, _window, cx| {
                shell.set_ticket_filter(target_filter, cx);
            }),
        )
        .child(label.to_string())
}

/// Ticket grouping bucket rendered in the Tickets Panel, controlling row click behavior and badges.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionKind {
    /// Unblocked, unassigned Tickets that open the Enter-to-go Dispatch launcher on click.
    Frontier,
    /// Tickets linked to a live Session that focus that Session on click.
    Active,
    /// Tickets waiting on open blockers, rendered dimmed and non-dispatchable.
    Blocked,
}

/// Visual configuration passed into `render_section` for one Tickets Panel bucket.
struct SectionDisplay<'a> {
    /// Section heading text displayed above the ticket rows.
    title: &'a str,
    /// RGB hex accent color for the leading section dot.
    accent_color: u32,
    /// Whether each row should display its `owner/repo` badge (enabled in `AllWatchedRepos` mode).
    show_repo_badge: bool,
    /// Grouping bucket controlling row affordances and dimming.
    kind: SectionKind,
    /// Active theme palette for borders, surfaces, and text.
    colors: ThemeColors,
}

/// Renders a titled Tickets Panel section (`Frontier`, `Active`, or `Blocked`) or a muted `None` placeholder.
fn render_section(
    display: SectionDisplay<'_>,
    tickets: &[GroupedTicket],
    controller: &CockpitController,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let SectionDisplay {
        title,
        accent_color,
        show_repo_badge,
        kind,
        colors,
    } = display;
    let mut section = div().flex().flex_col().gap_1p5().child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .px_0p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .size(px(TICKET_STATUS_DOT_PX))
                            .rounded_full()
                            .bg(rgb(accent_color)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(colors.text_secondary))
                            .child(format!("{title} ({})", tickets.len())),
                    ),
            ),
    );

    if tickets.is_empty() {
        section = section.child(
            div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child("None"),
        );
        return section;
    }

    for ticket in tickets {
        section = section.child(render_ticket_row(
            ticket,
            controller,
            show_repo_badge,
            kind,
            colors,
            cx,
        ));
    }

    section
}

/// Renders one Ticket card with issue number, badges, title, and click action (focus linked Session or open Dispatch launcher).
fn render_ticket_row(
    ticket: &GroupedTicket,
    controller: &CockpitController,
    show_repo_badge: bool,
    kind: SectionKind,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let record = &ticket.record;
    let ticket_id: TicketId = record.id.clone();
    let linked_session = ticket
        .linked_session_id
        .and_then(|session_id| controller.session(session_id));

    let mut meta_row = div().flex().items_center().flex_wrap().gap_1().child(
        div()
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(colors.text_muted))
            .child(format!("#{}", record.number)),
    );

    if show_repo_badge {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(record.repository.name().to_string()),
        );
    }

    if record.is_ready_for_agent() && kind == SectionKind::Frontier {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_surface_active))
                .text_xs()
                .text_color(rgb(colors.status_running))
                .child("ready"),
        );
    }

    if record.sub_issue_total > 0 {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(format!(
                    "{}/{} sub",
                    record.sub_issue_completed, record.sub_issue_total
                )),
        );
    }

    if let Some(parent) = record.parent_number {
        meta_row = meta_row.child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_muted))
                .child(format!("↳ #{parent}")),
        );
    }

    if kind == SectionKind::Blocked {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(colors.bg_panel))
                .text_xs()
                .text_color(rgb(colors.status_attention))
                .child(format!("{} blocked", ticket.active_blocker_count)),
        );
    }

    let mut row = div()
        .id(SharedString::from(format!(
            "ticket-row-{}",
            ticket_id.as_str()
        )))
        .p_2()
        .rounded_md()
        .bg(rgb(colors.bg_surface))
        .border_1()
        .border_color(if kind == SectionKind::Active {
            rgb(colors.border_accent)
        } else {
            rgb(colors.border_subtle)
        })
        .flex()
        .flex_col()
        .gap_1()
        .child(meta_row)
        .child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_primary))
                .child(record.title.clone()),
        );

    if let Some(session) = linked_session {
        let focus_ticket_id = ticket_id.clone();
        row = row
            .cursor_pointer()
            .hover(|style| style.bg(rgb(colors.bg_surface_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, window, cx| {
                    shell.focus_ticket_by_id(&focus_ticket_id, window, cx);
                }),
            )
            .child(
                div()
                    .pt_0p5()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .size(px(TICKET_STATUS_DOT_PX))
                            .rounded_full()
                            .bg(rgb(status_color(session.status, colors))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .truncate()
                            .child(format!("Focus {}", session.title)),
                    ),
            );
    } else if kind == SectionKind::Frontier {
        let dispatch_record = record.clone();
        row = row.child(
            div().pt_0p5().flex().justify_end().child(
                div()
                    .id(SharedString::from(format!(
                        "dispatch-ticket-{}",
                        ticket_id.as_str()
                    )))
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.accent_primary))
                    .hover(|style| style.bg(rgb(colors.accent_primary_hover)))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(colors.text_primary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, window, cx| {
                            cx.stop_propagation();
                            shell.open_dispatch_launcher(dispatch_record.clone(), window, cx);
                        }),
                    )
                    .child("Dispatch"),
            ),
        );
    }

    row
}

/// Renders a selectable pill button inside the Dispatch launcher for choosing a target Host or agent CLI.
fn render_selector_pill(
    colors: ThemeColors,
    id: String,
    label: String,
    selected: bool,
    on_click: impl Fn(
        &mut CockpitShell,
        &gpui::MouseDownEvent,
        &mut gpui::Window,
        &mut Context<CockpitShell>,
    ) + 'static,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .px_2()
        .py_0p5()
        .rounded_sm()
        .cursor_pointer()
        .border_1()
        .border_color(if selected {
            rgb(colors.border_accent)
        } else {
            rgb(colors.border_subtle)
        })
        .bg(if selected {
            rgb(colors.bg_surface_active)
        } else {
            rgb(colors.bg_panel)
        })
        .text_xs()
        .text_color(rgb(colors.text_primary))
        .on_mouse_down(MouseButton::Left, cx.listener(on_click))
        .child(label)
}

/// Renders the inline Enter-to-go Dispatch launcher displaying Host/agent pills, branch/worktree preview, and Launch/Cancel controls.
fn render_dispatch_launcher(
    controller: &CockpitController,
    launcher: &DispatchLauncherState,
    colors: ThemeColors,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let mut host_row = div().flex().items_center().flex_wrap().gap_1();
    for host in controller.hosts() {
        let host_id = host.id.clone();
        let label = host.id.as_str().to_string();
        let selected = launcher.selected_host_id == host_id;
        host_row = host_row.child(render_selector_pill(
            colors,
            format!("dispatch-host-{label}"),
            label,
            selected,
            move |shell, _, _window, cx| {
                shell.select_dispatch_host(host_id.clone(), cx);
            },
            cx,
        ));
    }

    let mut agent_options: Vec<String> = DISPATCH_AGENT_PRESETS
        .iter()
        .map(|preset| (*preset).to_string())
        .collect();
    if !agent_options
        .iter()
        .any(|candidate| candidate == &launcher.selected_agent)
    {
        agent_options.push(launcher.selected_agent.clone());
    }

    let mut agent_row = div().flex().items_center().flex_wrap().gap_1();
    for agent in agent_options {
        let selected = launcher.selected_agent == agent;
        let agent_for_click = agent.clone();
        agent_row = agent_row.child(render_selector_pill(
            colors,
            format!("dispatch-agent-{agent}"),
            agent,
            selected,
            move |shell, _, _window, cx| {
                shell.select_dispatch_agent(agent_for_click.clone(), cx);
            },
            cx,
        ));
    }

    let mut panel = div()
        .id("tickets-dispatch-launcher")
        .p_2p5()
        .rounded_md()
        .bg(rgb(colors.bg_surface_active))
        .border_1()
        .border_color(rgb(colors.border_accent))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(colors.text_primary))
                        .child(format!("Dispatch #{}", launcher.ticket.number)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("↵ Go · Esc"),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(colors.text_secondary))
                .child(launcher.ticket.title.clone()),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("Host"),
                )
                .child(host_row),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.text_muted))
                        .child("Agent"),
                )
                .child(agent_row),
        );

    match &launcher.cached_preview {
        Ok(plan) => {
            panel = panel.child(
                div()
                    .p_1p5()
                    .rounded_sm()
                    .bg(rgb(colors.bg_panel))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_secondary))
                            .truncate()
                            .child(format!("Branch: {}", plan.branch_name)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(colors.text_muted))
                            .truncate()
                            .child(format!("Worktree: {}", plan.worktree_path)),
                    ),
            );
            if let Some(error) = &launcher.error {
                panel = panel.child(
                    div()
                        .text_xs()
                        .text_color(rgb(colors.status_error))
                        .child(error.clone()),
                );
            }
        }
        Err(reason) => {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(rgb(colors.status_error))
                    .child(reason.clone()),
            );
        }
    }

    panel.child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap_1p5()
            .child(
                div()
                    .id("dispatch-cancel-button")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.bg_panel))
                    .border_1()
                    .border_color(rgb(colors.border_subtle))
                    .text_xs()
                    .text_color(rgb(colors.text_secondary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, _window, cx| {
                            shell.cancel_ticket_dispatch(cx);
                        }),
                    )
                    .child("Cancel"),
            )
            .child(
                div()
                    .id("dispatch-confirm-button")
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(colors.accent_primary))
                    .hover(|style| style.bg(rgb(colors.accent_primary_hover)))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(colors.text_primary))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|shell, _, window, cx| {
                            shell.confirm_ticket_dispatch(window, cx);
                        }),
                    )
                    .child(if launcher.launching {
                        "Launching…"
                    } else {
                        "Launch ↵"
                    }),
            ),
    )
}

#[cfg(test)]
mod tests {
    use code_buddy_core::{CoreError, HostId, RepoSlug, TicketFilter, TicketsConfig};

    use super::TicketsPanelState;

    #[test]
    fn watched_repos_includes_remote_discovered_repos_without_polluting_local_paths()
    -> Result<(), CoreError> {
        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        let remote_repo = RepoSlug::parse("constdecimalserrno/remote-only")?;
        state.discovered_repos.insert(remote_repo.clone());

        assert_eq!(state.watched_repos(), vec![remote_repo.clone()]);
        assert_eq!(
            state.resolve_repo_root_for_host(&remote_repo, Some(&code_buddy_core::HostKind::Local)),
            None
        );
        Ok(())
    }

    #[test]
    fn update_loading_flag_tracks_only_active_session_lookup_in_current_repo_mode()
    -> Result<(), CoreError> {
        let mut state = TicketsPanelState::new(TicketsConfig::default(), None);
        state.filter = TicketFilter::CurrentRepo;

        let active_key = (
            HostId::new("mini"),
            "/Volumes/Tabletop/Office/a".to_string(),
        );
        let other_key = (
            HostId::new("mini"),
            "/Volumes/Tabletop/Office/b".to_string(),
        );
        state.in_flight_dir_lookups.insert(other_key);

        state.update_loading_flag(Some(&active_key));
        assert!(!state.loading);

        state.in_flight_dir_lookups.insert(active_key.clone());
        state.update_loading_flag(Some(&active_key));
        assert!(state.loading);

        state.current_repo = Some(RepoSlug::parse("constdecimalserrno/a")?);
        state.update_loading_flag(Some(&active_key));
        assert!(!state.loading);
        Ok(())
    }
}

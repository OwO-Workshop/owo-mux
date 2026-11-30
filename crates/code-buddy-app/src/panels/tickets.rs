use std::collections::BTreeMap;

use code_buddy_core::{
    CockpitController, DispatchPlan, DispatchRequest, GroupedTicket, GroupedTickets, HostId,
    RepoSlug, TicketFilter, TicketId, TicketRecord, TicketsConfig, group_tickets,
    merge_watched_repos, plan_worktree_dispatch,
};
use gpui::{Context, MouseButton, SharedString, Task, div, prelude::*, px, rgb};

use crate::cockpit_shell::CockpitShell;
use crate::panels::status_color;
use crate::theme;

/// Supported preset coding agent CLIs offered in the Enter-to-go Dispatch launcher.
const DISPATCH_AGENT_PRESETS: [&str; 4] = ["agy", "claude", "codex", "zsh"];

/// Active pre-filled state of the Enter-to-go worktree Dispatch launcher.
#[derive(Debug, Clone)]
pub(crate) struct DispatchLauncherState {
    pub ticket: TicketRecord,
    pub selected_host_id: HostId,
    pub selected_agent: String,
    pub repo_root: Option<String>,
    pub launching: bool,
    pub error: Option<String>,
}

impl DispatchLauncherState {
    /// Computes the live worktree Dispatch preview plan when a checkout path is available.
    pub(crate) fn preview_plan(&self) -> Result<DispatchPlan, String> {
        let Some(repo_root) = self.repo_root.as_ref() else {
            return Err(format!(
                "No checkout path known for {}. Add it under [repos] in ~/.config/code-buddy/config.toml.",
                self.ticket.repository
            ));
        };
        plan_worktree_dispatch(&DispatchRequest {
            ticket: self.ticket.clone(),
            repo_root: repo_root.clone(),
            host_id: self.selected_host_id.clone(),
            agent_command: self.selected_agent.clone(),
        })
        .map_err(|err| err.to_string())
    }
}

/// UI and background-sync state for the collapsible right-hand Tickets Panel.
pub(crate) struct TicketsPanelState {
    pub config: TicketsConfig,
    pub discovered_repo_paths: BTreeMap<RepoSlug, String>,
    pub current_repo: Option<RepoSlug>,
    pub filter: TicketFilter,
    pub records: Vec<TicketRecord>,
    pub loading: bool,
    pub status_error: Option<String>,
    pub dispatch_launcher: Option<DispatchLauncherState>,
    pub refresh_task: Option<Task<()>>,
    pub dispatch_task: Option<Task<()>>,
}

impl TicketsPanelState {
    /// Initializes panel state from parsed `config.toml` and any initially discovered local repo.
    pub(crate) fn new(
        config: TicketsConfig,
        initial_repo: Option<(RepoSlug, String)>,
        config_error: Option<String>,
    ) -> Self {
        let mut discovered_repo_paths = BTreeMap::new();
        let current_repo = if let Some((slug, root)) = initial_repo {
            discovered_repo_paths.insert(slug.clone(), root);
            Some(slug)
        } else {
            None
        };
        let filter = if current_repo.is_some() {
            TicketFilter::CurrentRepo
        } else {
            TicketFilter::AllWatchedRepos
        };

        Self {
            config,
            discovered_repo_paths,
            current_repo,
            filter,
            records: Vec::new(),
            loading: false,
            status_error: config_error,
            dispatch_launcher: None,
            refresh_task: None,
            dispatch_task: None,
        }
    }

    /// Returns whether the Enter-to-go Dispatch launcher is currently open.
    pub(crate) fn has_open_dispatch_launcher(&self) -> bool {
        self.dispatch_launcher.is_some()
    }

    /// Returns deduplicated watched repos from `config.toml` plus active Session git remotes.
    pub(crate) fn watched_repos(&self) -> Vec<RepoSlug> {
        let discovered: Vec<RepoSlug> = self.discovered_repo_paths.keys().cloned().collect();
        merge_watched_repos(&self.config.watched_repos, &discovered)
    }

    /// Resolves the checkout root path for `repo` (preferring `[repos]` config over local discovery).
    pub(crate) fn resolve_repo_root(&self, repo: &RepoSlug) -> Option<String> {
        self.config
            .repo_paths
            .get(repo)
            .or_else(|| self.discovered_repo_paths.get(repo))
            .cloned()
    }

    /// Records a discovered `(RepoSlug, checkout_root)` from an open Session's working directory.
    pub(crate) fn record_discovered_repo(
        &mut self,
        slug: RepoSlug,
        root: String,
        set_current: bool,
    ) {
        self.discovered_repo_paths
            .entry(slug.clone())
            .or_insert(root);
        if set_current {
            self.current_repo = Some(slug);
        }
    }

    /// Opens the pre-filled Dispatch launcher for `ticket` using `config.toml` defaults.
    pub(crate) fn open_dispatch_launcher(&mut self, ticket: TicketRecord) {
        let repo_root = self.resolve_repo_root(&ticket.repository);
        self.dispatch_launcher = Some(DispatchLauncherState {
            ticket,
            selected_host_id: self.config.default_host.clone(),
            selected_agent: self.config.default_agent.clone(),
            repo_root,
            launching: false,
            error: None,
        });
    }

    /// Groups loaded `TicketRecord`s into Frontier, Active, and Blocked sections for display.
    pub(crate) fn grouped(&self, controller: &CockpitController) -> GroupedTickets {
        let linked = controller.linked_sessions_by_ticket();
        group_tickets(
            &self.records,
            &linked,
            self.filter,
            self.current_repo.as_ref(),
        )
    }
}

/// Renders the live collapsible right-hand Tickets Panel (Frontier / Active / Blocked + Dispatch).
pub(crate) fn render_tickets_panel(
    controller: &CockpitController,
    state: &TicketsPanelState,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let grouped = state.grouped(controller);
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
        content = content.child(render_dispatch_launcher(controller, launcher, cx));
    }

    if let Some(err_msg) = &state.status_error {
        content = content.child(
            div()
                .p_2()
                .rounded_md()
                .bg(rgb(theme::BG_SURFACE))
                .border_1()
                .border_color(rgb(theme::STATUS_ERROR))
                .text_xs()
                .text_color(rgb(theme::STATUS_ERROR))
                .child(err_msg.clone()),
        );
    }

    if watched_repos.is_empty() && !state.loading {
        content = content.child(
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(theme::BG_SURFACE))
                .border_1()
                .border_color(rgb(theme::BORDER_SUBTLE))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .child("No watched repositories yet"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_SECONDARY))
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
                .bg(rgb(theme::BG_SURFACE))
                .border_1()
                .border_color(rgb(theme::BORDER_SUBTLE))
                .text_xs()
                .text_color(rgb(theme::TEXT_SECONDARY))
                .child(empty_hint),
        );
    } else {
        content = content
            .child(render_section(
                "FRONTIER",
                theme::STATUS_RUNNING,
                &grouped.frontier,
                controller,
                show_repo_badge,
                SectionKind::Frontier,
                cx,
            ))
            .child(render_section(
                "ACTIVE",
                theme::BORDER_ACCENT,
                &grouped.active,
                controller,
                show_repo_badge,
                SectionKind::Active,
                cx,
            ))
            .child(render_section(
                "BLOCKED",
                theme::STATUS_ATTENTION,
                &grouped.blocked,
                controller,
                show_repo_badge,
                SectionKind::Blocked,
                cx,
            ));
    }

    div()
        .flex_shrink_0()
        .w(px(theme::TICKETS_PANEL_WIDTH_PX))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(theme::BG_PANEL))
        .border_l_1()
        .border_color(rgb(theme::BORDER_SUBTLE))
        .child(
            div()
                .flex_shrink_0()
                .h(px(theme::BUDDIES_SLIVER_HEIGHT_PX))
                .px_3()
                .flex()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(rgb(theme::BORDER_SUBTLE))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT_PRIMARY))
                                .child("Tickets"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::TEXT_MUTED))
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
                                .bg(rgb(theme::BG_SURFACE))
                                .border_1()
                                .border_color(rgb(theme::BORDER_SUBTLE))
                                .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
                                .text_xs()
                                .text_color(rgb(theme::TEXT_PRIMARY))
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
                                .text_color(rgb(theme::TEXT_MUTED))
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
                .border_color(rgb(theme::BORDER_SUBTLE))
                .child(render_filter_pill(
                    "tickets-filter-current",
                    &current_repo_label,
                    state.filter == TicketFilter::CurrentRepo,
                    TicketFilter::CurrentRepo,
                    cx,
                ))
                .child(render_filter_pill(
                    "tickets-filter-all",
                    &format!("All Repos ({})", watched_repos.len()),
                    state.filter == TicketFilter::AllWatchedRepos,
                    TicketFilter::AllWatchedRepos,
                    cx,
                )),
        )
        .child(content)
}

fn render_filter_pill(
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
            rgb(theme::BORDER_ACCENT)
        } else {
            rgb(theme::BORDER_SUBTLE)
        })
        .bg(if selected {
            rgb(theme::BG_SURFACE_ACTIVE)
        } else {
            rgb(theme::BG_SURFACE)
        })
        .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
        .text_xs()
        .text_color(if selected {
            rgb(theme::TEXT_PRIMARY)
        } else {
            rgb(theme::TEXT_SECONDARY)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SectionKind {
    Frontier,
    Active,
    Blocked,
}

fn render_section(
    title: &str,
    accent_color: u32,
    items: &[GroupedTicket],
    controller: &CockpitController,
    show_repo_badge: bool,
    kind: SectionKind,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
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
                    .child(div().size(px(6.0)).rounded_full().bg(rgb(accent_color)))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(format!("{title} ({})", items.len())),
                    ),
            ),
    );

    if items.is_empty() {
        section = section.child(
            div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("None"),
        );
        return section;
    }

    for item in items {
        section = section.child(render_ticket_card(
            item,
            controller,
            show_repo_badge,
            kind,
            cx,
        ));
    }

    section
}

fn render_ticket_card(
    item: &GroupedTicket,
    controller: &CockpitController,
    show_repo_badge: bool,
    kind: SectionKind,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let record = &item.record;
    let ticket_id: TicketId = record.id.clone();
    let linked_session = item
        .linked_session_id
        .and_then(|session_id| controller.session(session_id));

    let mut meta_row = div().flex().items_center().flex_wrap().gap_1().child(
        div()
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(theme::TEXT_MUTED))
            .child(format!("#{}", record.number)),
    );

    if show_repo_badge {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(theme::BG_PANEL))
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child(record.repository.name().to_string()),
        );
    }

    if record.is_ready_for_agent() && kind == SectionKind::Frontier {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(theme::BG_SURFACE_ACTIVE))
                .text_xs()
                .text_color(rgb(theme::STATUS_RUNNING))
                .child("ready"),
        );
    }

    if record.sub_issue_total > 0 {
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(theme::BG_PANEL))
                .text_xs()
                .text_color(rgb(theme::TEXT_SECONDARY))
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
                .text_color(rgb(theme::TEXT_MUTED))
                .child(format!("↳ #{parent}")),
        );
    }

    if kind == SectionKind::Blocked {
        let blocker_text = if record.open_blocker_count > 0 {
            format!("{} blocked", record.open_blocker_count)
        } else {
            format!("{} blocked", record.blocked_by_numbers.len())
        };
        meta_row = meta_row.child(
            div()
                .px_1()
                .rounded_sm()
                .bg(rgb(theme::BG_PANEL))
                .text_xs()
                .text_color(rgb(theme::STATUS_ATTENTION))
                .child(blocker_text),
        );
    }

    let mut card = div()
        .id(SharedString::from(format!(
            "ticket-card-{}",
            ticket_id.as_str()
        )))
        .p_2()
        .rounded_md()
        .bg(rgb(theme::BG_SURFACE))
        .border_1()
        .border_color(if kind == SectionKind::Active {
            rgb(theme::BORDER_ACCENT)
        } else {
            rgb(theme::BORDER_SUBTLE)
        })
        .flex()
        .flex_col()
        .gap_1()
        .child(meta_row)
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::TEXT_PRIMARY))
                .child(record.title.clone()),
        );

    if let Some(session) = linked_session {
        let focus_ticket_id = ticket_id.clone();
        card = card
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::BG_SURFACE_HOVER)))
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
                            .size(px(6.0))
                            .rounded_full()
                            .bg(rgb(status_color(session.status))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .truncate()
                            .child(format!("Focus {}", session.title)),
                    ),
            );
    } else if kind == SectionKind::Frontier {
        let dispatch_record = record.clone();
        card = card.child(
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
                    .bg(rgb(theme::ACCENT_PRIMARY))
                    .hover(|style| style.bg(rgb(theme::ACCENT_PRIMARY_HOVER)))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(theme::TEXT_PRIMARY))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, _, _window, cx| {
                            cx.stop_propagation();
                            shell.open_dispatch_launcher(dispatch_record.clone(), cx);
                        }),
                    )
                    .child("Dispatch"),
            ),
        );
    }

    card
}

fn render_dispatch_launcher(
    controller: &CockpitController,
    launcher: &DispatchLauncherState,
    cx: &mut Context<CockpitShell>,
) -> impl IntoElement {
    let preview = launcher.preview_plan();

    let mut host_row = div().flex().items_center().flex_wrap().gap_1();
    for host in controller.hosts() {
        let host_id = host.id.clone();
        let selected = launcher.selected_host_id == host_id;
        host_row = host_row.child(
            div()
                .id(SharedString::from(format!(
                    "dispatch-host-{}",
                    host_id.as_str()
                )))
                .px_2()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .border_1()
                .border_color(if selected {
                    rgb(theme::BORDER_ACCENT)
                } else {
                    rgb(theme::BORDER_SUBTLE)
                })
                .bg(if selected {
                    rgb(theme::BG_SURFACE_ACTIVE)
                } else {
                    rgb(theme::BG_PANEL)
                })
                .text_xs()
                .text_color(rgb(theme::TEXT_PRIMARY))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        shell.select_dispatch_host(host_id.clone(), cx);
                    }),
                )
                .child(host.id.as_str().to_string()),
        );
    }

    let mut agent_row = div().flex().items_center().flex_wrap().gap_1();
    for agent in DISPATCH_AGENT_PRESETS {
        let selected = launcher.selected_agent == agent;
        agent_row = agent_row.child(
            div()
                .id(SharedString::from(format!("dispatch-agent-{agent}")))
                .px_2()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .border_1()
                .border_color(if selected {
                    rgb(theme::BORDER_ACCENT)
                } else {
                    rgb(theme::BORDER_SUBTLE)
                })
                .bg(if selected {
                    rgb(theme::BG_SURFACE_ACTIVE)
                } else {
                    rgb(theme::BG_PANEL)
                })
                .text_xs()
                .text_color(rgb(theme::TEXT_PRIMARY))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, _, _window, cx| {
                        shell.select_dispatch_agent(agent.to_string(), cx);
                    }),
                )
                .child(agent),
        );
    }

    let mut panel = div()
        .id("tickets-dispatch-launcher")
        .p_2p5()
        .rounded_md()
        .bg(rgb(theme::BG_SURFACE_ACTIVE))
        .border_1()
        .border_color(rgb(theme::BORDER_ACCENT))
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
                        .text_color(rgb(theme::TEXT_PRIMARY))
                        .child(format!("Dispatch #{}", launcher.ticket.number)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("↵ Go · Esc"),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::TEXT_SECONDARY))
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
                        .text_color(rgb(theme::TEXT_MUTED))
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
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("Agent"),
                )
                .child(agent_row),
        );

    match &preview {
        Ok(plan) => {
            panel = panel.child(
                div()
                    .p_1p5()
                    .rounded_sm()
                    .bg(rgb(theme::BG_PANEL))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .truncate()
                            .child(format!("Branch: {}", plan.branch_name)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .truncate()
                            .child(format!("Worktree: {}", plan.worktree_path)),
                    ),
            );
        }
        Err(reason) => {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::STATUS_ERROR))
                    .child(reason.clone()),
            );
        }
    }

    if let Some(error) = &launcher.error {
        panel = panel.child(
            div()
                .text_xs()
                .text_color(rgb(theme::STATUS_ERROR))
                .child(error.clone()),
        );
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
                    .bg(rgb(theme::BG_PANEL))
                    .border_1()
                    .border_color(rgb(theme::BORDER_SUBTLE))
                    .text_xs()
                    .text_color(rgb(theme::TEXT_SECONDARY))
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
                    .bg(rgb(theme::ACCENT_PRIMARY))
                    .hover(|style| style.bg(rgb(theme::ACCENT_PRIMARY_HOVER)))
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(theme::TEXT_PRIMARY))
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

# OwO Mux

Native macOS multi-agent terminal cockpit organizing local and remote coding agent sessions, visual buddies, artifacts, and open tickets in one modular panel host.

## Language

**Host**:
A machine capable of running coding agent terminals, either the local machine or a remote SSH target such as a build workstation.
_Avoid_: Node, server, machine, target

**Session**:
A single persistent terminal process running on a Host—typically hosting an interactive coding agent (`agy`, `claude`, `codex`) or shell—with a live status (`Running`, `NeedsAttention`, `Stopped`, or `Error`).
_Avoid_: Chat, thread, tab, conversation

**Panel**:
A modular, dockable UI region inside the OwO Mux window (such as the Sidebar, Terminal, Tickets panel, Artifact viewer, or custom visualization).
_Avoid_: Widget, view, window, plugin

**Buddy**:
The animated character representing a single Session inline on its Left Sidebar row (`IconPackId::OwOStandard` 16-character minimal 2-color Pincer-family roster: `Pincer`, `Owo`, `Neko`, `Clack`, `Pip`, `Hex`, `Spark`, `Wisp`, `Hoot`, `Squid`, `Sprout`, `Byte`, `Moth`, `Bolt`, `Shell`, `Cloud`; or auto-detected `IconPackId::Agent` icons), visually reflecting that Session's live state and linked Ticket.
_Avoid_: Avatar, mascot, sprite, pet

**Ticket**:
A tracked unit of work (such as a GitHub Issue or Wayfinder child issue) shown in the Tickets panel that can be linked to an active Session or dispatched into a fresh worktree Session.
_Avoid_: Task, card, story, item

**Artifact**:
A reviewable output produced by an agent—either a live URL or a local HTML file/folder—rendered inside an Artifact Panel.
_Avoid_: Preview, report, attachment

**Keep Alive**:
The always-on workspace power assertion that prevents idle macOS sleep on the local Host and surfaces which remote-Host Sessions persist independently when the laptop lid closes.
_Avoid_: Caffeine, awake mode, lock

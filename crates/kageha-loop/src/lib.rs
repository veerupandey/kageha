//! Offline reduction of the Kageha run journal.
pub mod harness;
pub mod checkout;
pub mod session_client;
pub mod ui_protocol;
pub mod native_chat;
pub mod server;
pub(crate) mod http;
pub(crate) mod browser_user_session;
pub(crate) mod ui_event_buffer;
pub(crate) mod ui_knowledge;
pub mod ssh;
pub mod webui;

pub use kageha_runtime::*;

pub(crate) mod browser_client;
pub(crate) mod lean_browser;
pub(crate) mod macos_browser;
pub(crate) mod ui_approvals;
mod ui_questions;
pub(crate) mod ui_task_plan;
pub(crate) mod ui_tools;
mod ui_web_search;
mod ui_research;
mod ui_history;
mod ui_discovery;
mod ui_plugin_catalog;
mod ui_plugin_apps;
mod ui_plugin_components;
pub(crate) mod ui_plugins;
pub(crate) mod service_host;
pub(crate) mod ui_uploads;
pub(crate) mod web_browser;

pub(crate) mod ui_agents;
pub(crate) mod ui_jobs;
pub(crate) use kageha_channels::schedule_timing;
pub(crate) mod ui_schedules;
pub(crate) mod ui_usage_allowance;
mod ui_channel_handoff;
mod ui_task_review;
mod ui_work_inbox;
pub(crate) mod ui_team_dispatch;
pub(crate) mod ui_team_log;
mod ui_canvas;
mod ui_surfaces;
pub(crate) mod ui_triggers;
pub(crate) mod ui_recall;
pub(crate) mod ui_control;
pub(crate) mod ui_preview;
pub(crate) mod ui_persistence;
pub(crate) mod ui_execution_policy;
pub(crate) mod ui_pause;
pub(crate) mod ui_settings;
pub(crate) use kageha_auth::store as ui_store;

pub(crate) mod ui_legacy;

pub(crate) mod ui_mcp;
mod ui_extension_settings;
mod ui_mcp_oauth;
mod ui_mcp_mtls;

pub(crate) mod ui_skills;
mod ui_remote_skills;
pub(crate) mod ui_projects;
pub(crate) mod ui_worktrees;
pub(crate) mod ui_hooks;
mod ui_session_lifecycle;

pub use kageha_auth::documents;
pub(crate) use kageha_auth::http as native_io;



pub(crate) mod ui_effects;
pub(crate) mod ui_remote;

mod gmail_send;
mod ui_email;
mod native_auth;
pub(crate) use kageha_auth::account_labels as ui_account_labels;

pub(crate) mod native_media;

pub(crate) mod native_channels;

pub(crate) mod docker_desktop;
mod machine_io;
mod linux_session;
pub(crate) mod ui_attachments;
mod ui_media_input;
pub(crate) mod ui_vision;

#[cfg(feature="computer")]
pub(crate) mod computer_host;
pub(crate) mod ui_overlay;
#[cfg(all(feature="computer", unix))]
mod live_session;
#[cfg(any(test, all(feature="computer", unix)))]
mod live_visual;
#[cfg(not(feature="computer"))]
#[path="computer_disabled.rs"]
pub(crate) mod computer_host;

pub(crate) mod runtime_host;

mod ui_session_transfer;

pub(crate) mod ui_session_events;
pub(crate) mod ui_global_events;

pub(crate) mod ui_workspace;
pub(crate) mod ui_eval;
pub(crate) mod ui_handoff;
pub(crate) mod ui_workspace_api;
pub(crate) mod ui_host_files;
pub(crate) mod ui_shell;
pub(crate) mod supervisor;
pub(crate) mod component_restarts;
pub(crate) mod ui_tool_spill;
pub(crate) mod ui_connector_api;
pub(crate) mod ui_read_cache;
mod ui_tool_outcomes;
pub(crate) mod ui_tool_errors;
mod ui_context_file;
pub(crate) mod ui_continuity;
pub(crate) mod ui_storage_hygiene;
mod ui_prompt;
mod ui_decide;
mod ui_prompt_budget;
mod ui_verification;

pub(crate) mod ui_job_controls;
pub(crate) mod ui_turn_checkpoints;
pub(crate) mod ui_turn_failure;
pub(crate) mod ui_credentials;
mod ui_credentials_remote;
pub(crate) mod model_router;

pub(crate) mod ui_job_worktrees;


pub(crate) mod agent_host;
pub(crate) mod ui_secret_scan;
#[cfg(test)]
mod audited_session_tests;
#[cfg(test)]
mod tool_list_tests;
#[cfg(test)]
mod connector_cli_tests;
#[cfg(test)]
mod ui_worker_workspace_tests;
#[cfg(test)]
mod ui_workspace_inputs_tests;
#[cfg(test)]
mod ui_turn_failure_tests;
#[cfg(test)]
mod ui_attachment_replay_tests;

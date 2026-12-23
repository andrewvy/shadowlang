//! shadow-server's integration tests in one binary, so a change links one test program instead of
//! 33. Tests that change process-wide state (the hash version written, environment
//! variables) stay in binaries of their own next to this folder.

mod away;
mod background;
mod bind_fallback;
mod compile_warm;
mod follow;
mod gc;
mod http_client;
mod jobs_on_time;
mod jobs_sql;
mod library_tables;
mod own_pages;
mod serve;
mod socket_open;
mod sql;
mod steps;
mod tls;
mod too_old;
mod topics;
#[path = "../web/mod.rs"]
mod web;
mod web_assets;
mod web_client_ip;
mod web_config;
mod web_cookie_options;
mod web_cookies;
mod web_decode;
mod web_derived;
mod web_encode;
mod web_errors;
mod web_events;
mod web_extract;
mod web_forward;
mod web_islands;
mod web_live;
mod web_live_back;
mod web_methods;
mod web_objects;
mod web_policy;
mod web_random;
mod web_rate_limit;
mod web_receive;
mod web_request_id;
mod web_respond;
mod web_results;
mod web_router;
mod web_rules;
mod web_settings;
mod web_store_fixtures;
mod web_tasks;
mod web_text_chars;
mod web_timeout;
mod web_uploads;
mod where_it_failed;
mod workflows;

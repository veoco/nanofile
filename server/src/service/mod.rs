//! Business logic service layer — all domain-level operations, organized by domain.
//!
//! Services depend on repository traits and domain types; they never import axum or HTTP concerns.

pub mod activity;
pub mod admin;
pub mod api_key;
pub mod auth;
pub mod credential;
pub mod facades;
pub mod face_tags;
pub mod fs;
pub mod index;
pub mod mail;
pub mod permission;
pub mod registry;
pub mod repo;
pub mod sharing;
pub mod sync;
pub mod upload;
pub mod urls;
pub mod user;

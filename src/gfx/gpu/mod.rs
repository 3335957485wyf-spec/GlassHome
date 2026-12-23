//! GPU glass pipeline (D3D11 + DirectComposition).
//!
//! * [`core`] — device, fullscreen passes, render targets, readback
//! * [`grabber`] — the grab thread: GDI reads of the plane rectangles
//! * [`capture`] — GPU un-blend of our own frames, hole filling, planes
//! * [`glass`] — HLSL twin of `render::glass_fx` (blur + glass shader)
//! * [`present`] — DirectComposition swap-chain presentation of a widget
//! * [`sys`] — per-widget GPU state and the pump

pub mod capture;
pub mod core;
pub mod glass;
pub mod grabber;
pub mod present;
pub mod sys;

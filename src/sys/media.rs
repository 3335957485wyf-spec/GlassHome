//! System media transport controls (SMTC): now-playing info and the
//! play/pause/next/previous transport buttons of the media panel.
//!
//! Every modern Windows player (Edge/Chromium media, Spotify, foobar2000 with
//! the SMTC plugin, Movies & TV, …) registers a global session that exposes
//! the same API, so one implementation controls them all.

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};

/// Snapshot of the current media session for the panel.
#[derive(Clone, Debug, Default)]
pub struct NowPlaying {
    /// False when no app has an active media session.
    pub has_session: bool,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// Playback position and track length, in seconds.
    pub position: f32,
    pub duration: f32,
}

pub struct Media {
    mgr: Option<Manager>,
}

impl Media {
    /// Requests the session manager. Works even when no player is open yet;
    /// sessions appear later without re-creating the manager.
    pub fn open() -> Self {
        let mgr = Manager::RequestAsync().and_then(|op| op.get()).ok();
        Self { mgr }
    }

    fn session(&self) -> Option<windows::Media::Control::GlobalSystemMediaTransportControlsSession> {
        self.mgr.as_ref().and_then(|m| m.GetCurrentSession().ok())
    }

    /// Reads the current session state. Metadata is fetched synchronously
    /// (the async property call resolves locally); callers poll this while
    /// the panel is open.
    pub fn snapshot(&self) -> NowPlaying {
        let Some(s) = self.session() else {
            return NowPlaying::default();
        };
        let mut np = NowPlaying {
            has_session: true,
            ..Default::default()
        };
        if let Ok(info) = s.GetPlaybackInfo() {
            if let Ok(st) = info.PlaybackStatus() {
                np.playing = matches!(st, PlaybackStatus::Playing | PlaybackStatus::Changing);
            }
        }
        if let Ok(props) = s.TryGetMediaPropertiesAsync().and_then(|op| op.get()) {
            if let Ok(t) = props.Title() {
                np.title = t.to_string();
            }
            if let Ok(a) = props.Artist() {
                np.artist = a.to_string();
            }
        }
        if let Ok(tl) = s.GetTimelineProperties() {
            let secs = |ts: windows::Foundation::TimeSpan| (ts.Duration as f64 / 1e7).max(0.0) as f32;
            if let Ok(p) = tl.Position() {
                np.position = secs(p);
            }
            if let Ok(e) = tl.EndTime() {
                np.duration = secs(e);
            }
        }
        np
    }

    pub fn toggle_play_pause(&self) {
        if let Some(s) = self.session() {
            if let Ok(op) = s.TryTogglePlayPauseAsync() {
                let _ = op.get();
            }
        }
    }

    pub fn next(&self) {
        if let Some(s) = self.session() {
            if let Ok(op) = s.TrySkipNextAsync() {
                let _ = op.get();
            }
        }
    }

    pub fn previous(&self) {
        if let Some(s) = self.session() {
            if let Ok(op) = s.TrySkipPreviousAsync() {
                let _ = op.get();
            }
        }
    }
}

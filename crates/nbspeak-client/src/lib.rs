//! nbspeak-client 库。

pub mod api;

pub mod audio {
    pub mod capture;
    pub mod devices;
    pub mod mic;
    pub mod playback;
    pub mod resample;
}

pub mod audio_prefs;

pub mod clipboard;

pub mod gigaedge;

pub mod identity_store;

pub mod session {
    pub mod mic_link;
    pub mod notices;
    pub mod playback_link;
    pub mod runner;
    pub mod snapshot;
    pub mod token_client;
}

pub mod ui;

pub mod update;

//! nbspeak-client 库。

pub mod api;

pub mod audio {
    pub mod capture;
    pub mod chain;
    pub mod devices;
    pub mod limiter;
    pub mod mic;
    pub mod monitor;
    pub mod normalizer;
    pub mod playback;
    pub mod resample;
    pub mod sfx;
    pub mod share_audio;
}

pub mod audio_prefs;

pub mod capture;

pub mod clipboard;

pub mod gigaedge;

pub mod identity_store;

pub mod session {
    pub mod mic_link;
    pub mod notices;
    pub mod p2p;
    pub mod playback_link;
    pub mod runner;
    pub mod screen_share;
    pub mod share_capture;
    pub mod snapshot;
    pub mod token_client;
}

pub mod ui;

pub mod update;

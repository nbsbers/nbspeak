//! nbspeak-client 库。

pub mod audio {
    pub mod capture;
    pub mod mic;
    pub mod playback;
    pub mod resample;
}

pub mod gigaedge;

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

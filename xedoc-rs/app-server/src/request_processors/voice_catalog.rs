use super::invalid_request;
use xedoc_app_server_protocol::JSONRPCErrorError;
use xedoc_app_server_protocol::ThreadVoice;
use xedoc_app_server_protocol::ThreadVoiceProvider;

const LOCAL_VOICES: &[(&str, &str, &str)] = &[
    ("en_US-joe-medium", "Joe · English", "en"),
    ("de_DE-thorsten-medium", "Thorsten · Deutsch", "de"),
];

// Built-in voices documented at https://developers.openai.com/api/docs/guides/live-conversations.
const LIVE_VOICES: &[(&str, &str)] = &[
    ("marin", "Marin · Default"),
    ("pearl", "Pearl · English"),
    ("quartz", "Quartz · English"),
    ("ripple", "Ripple · English"),
    ("halo", "Halo · English"),
    ("vesper", "Vesper · English"),
    ("willow", "Willow · English"),
    ("stone", "Stone · English"),
    ("gleam", "Gleam · English"),
    ("meridian", "Meridian · English"),
    ("bossa", "Bossa · Português"),
    ("tempo", "Tempo · Português"),
    ("beacon", "Beacon · English"),
    ("delta", "Delta · English"),
    ("cinder", "Cinder · English"),
    ("calandria", "Calandria · Español"),
    ("compas", "Compás · Español"),
    ("hornero", "Hornero · Español"),
    ("luciernaga", "Luciérnaga · Español"),
    ("destello", "Destello · Español"),
    ("nuri", "Nuri · Deutsch"),
    ("juni", "Juni · Deutsch"),
    ("flitz", "Flitz · Deutsch"),
    ("brise", "Brise · Français"),
    ("sillage", "Sillage · Français"),
    ("nira", "Nira · हिन्दी"),
    ("harema", "Harema · 日本語"),
    ("shida", "Shida · 日本語"),
    ("noeul", "Noeul · 한국어"),
];

pub(super) fn voices(live_available: bool) -> Vec<ThreadVoice> {
    let mut voices: Vec<_> = LOCAL_VOICES
        .iter()
        .map(|(id, name, _)| ThreadVoice {
            id: (*id).to_string(),
            name: (*name).to_string(),
            provider: ThreadVoiceProvider::Local,
        })
        .collect();
    if live_available {
        voices.extend(LIVE_VOICES.iter().map(|(id, name)| ThreadVoice {
            id: (*id).to_string(),
            name: (*name).to_string(),
            provider: ThreadVoiceProvider::Live,
        }));
    }
    voices
}

pub(super) fn live_voice(voice: Option<&str>) -> Result<&str, JSONRPCErrorError> {
    let voice = voice.unwrap_or("marin");
    if LIVE_VOICES.iter().any(|(id, _)| *id == voice) {
        Ok(voice)
    } else {
        Err(invalid_request("unknown GPT-Live voice"))
    }
}

pub(super) fn local_voice_locale(voice: &str) -> Result<&'static str, JSONRPCErrorError> {
    LOCAL_VOICES
        .iter()
        .find_map(|(id, _, locale)| (*id == voice).then_some(*locale))
        .ok_or_else(|| invalid_request("unknown local voice"))
}

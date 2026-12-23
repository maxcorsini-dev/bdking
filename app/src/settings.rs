//! Impostazioni di bdking, salvate in un file JSON nella cartella di
//! configurazione dell'utente, e file di progetto.

use std::path::PathBuf;

use bdr_job::runner::Priority;
use bdr_job::Output;
use bdr_plan::Target;
use serde::{Deserialize, Serialize};

/// Codificatore scelto nel menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderChoice {
    /// x265 per UHD e sorgenti HEVC, x264 per il resto (sul processore).
    X26x,
    NvEnc,
    QsvEnc,
    VceEnc,
}

impl EncoderChoice {
    pub const ALL: [EncoderChoice; 4] = [
        EncoderChoice::X26x,
        EncoderChoice::NvEnc,
        EncoderChoice::QsvEnc,
        EncoderChoice::VceEnc,
    ];

    pub fn label(self) -> &'static str {
        match self {
            EncoderChoice::X26x => "x264 e x265 (processore)",
            EncoderChoice::NvEnc => "NVEnc (scheda NVIDIA)",
            EncoderChoice::QsvEnc => "QSVEnc (grafica Intel)",
            EncoderChoice::VceEnc => "VCEEnc (scheda AMD)",
        }
    }

    pub fn tool(self) -> Option<bdr_tools::Tool> {
        match self {
            EncoderChoice::X26x => None,
            EncoderChoice::NvEnc => Some(bdr_tools::Tool::NvEncC),
            EncoderChoice::QsvEnc => Some(bdr_tools::Tool::QsvEncC),
            EncoderChoice::VceEnc => Some(bdr_tools::Tool::VceEncC),
        }
    }
}

/// Cosa si copia del disco.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Mode {
    /// Solo il titolo scelto, senza menu.
    #[default]
    Movie,
    /// Tutto il disco con i menu, senza le tracce tolte.
    FullDisc,
}

pub const QUALITY_LABELS: [&str; 5] = [
    "Buona (la più veloce)",
    "Molto buona (molto veloce)",
    "Migliore (veloce)",
    "Alta (predefinita)",
    "Massima (molto lenta)",
];

pub const PRIORITY_LABELS: [(Priority, &str); 3] = [
    (Priority::Normal, "Normale"),
    (Priority::Idle, "Bassa (predefinita)"),
    (Priority::High, "Alta"),
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,

    // Lingue
    pub audio_langs: Vec<String>,
    /// Tiene sempre la prima traccia audio, di solito la lingua originale.
    pub keep_original_audio: bool,
    pub one_audio_per_lang: bool,
    pub sub_langs: Vec<String>,
    pub one_sub_per_lang: bool,

    // Destinazione e uscita
    pub target: Target,
    pub custom_mb: u64,
    pub reserve_percent: f64,
    pub output: Output,
    pub work_dir: Option<PathBuf>,

    // Codifica
    pub encoder: EncoderChoice,
    pub quality: u8,
    pub two_pass: bool,
    pub priority: Priority,
    pub resize_720: bool,
    pub deinterlace: bool,

    // Audio
    /// Velocità del Dolby Digital quando si converte l'audio HD.
    pub ac3_kbps: u32,
    /// Converte da solo l'audio HD in Dolby Digital se serve per entrare nel disco.
    pub auto_convert_hd_audio: bool,

    // Generali
    pub remove_work_files: bool,
    pub save_log: bool,
    pub beep: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Movie,
            audio_langs: vec!["ita".into()],
            keep_original_audio: true,
            one_audio_per_lang: true,
            sub_langs: vec!["ita".into()],
            one_sub_per_lang: true,
            target: Target::Bd50,
            custom_mb: 23_500,
            reserve_percent: 1.5,
            output: Output::Iso,
            work_dir: None,
            encoder: EncoderChoice::X26x,
            quality: 3,
            two_pass: true,
            priority: Priority::Idle,
            resize_720: false,
            deinterlace: true,
            ac3_kbps: 640,
            auto_convert_hd_audio: false,
            remove_work_files: true,
            save_log: true,
            beep: true,
        }
    }
}

impl Settings {
    pub fn path() -> Option<PathBuf> {
        Some(config_dir()?.join("bdking").join("impostazioni.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(p) = Self::path() else {
            return Ok(());
        };
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(p, serde_json::to_string_pretty(self).unwrap_or_default())
    }

    pub fn custom_target(&self) -> Target {
        Target::Custom {
            bytes: self.custom_mb * 1_000_000,
        }
    }
}

fn config_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }
}

/// Scelte fatte su una traccia, salvate nel progetto.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackChoice {
    pub pid: u16,
    pub keep: bool,
    pub convert_kbps: Option<u32>,
}

/// Sottotitoli visibili quando parte il film.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartSubtitle {
    /// Nessuna scelta: i forzati nella lingua dell'audio, se ci sono.
    #[default]
    Auto,
    Off,
    Track(u16),
}

impl StartSubtitle {
    /// Traccia da mostrare. `kept` sono i sottotitoli tenuti: numero, lingua e
    /// se sono forzati.
    pub fn pick(self, kept: &[(u16, Option<&str>, bool)], audio: Option<&str>) -> Option<u16> {
        let audio = audio.map(normalize_lang);
        let found = match self {
            Self::Off => None,
            Self::Track(pid) => kept.iter().find(|t| t.0 == pid),
            Self::Auto => kept
                .iter()
                .find(|t| t.2 && audio.is_some() && t.1.map(normalize_lang) == audio),
        };
        found.map(|t| t.0)
    }
}

/// Progetto: disco (o file MKV), titolo, tracce scelte e impostazioni.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub disc: PathBuf,
    pub title: String,
    pub tracks: Vec<TrackChoice>,
    /// Tracce tolte nella copia del disco completo, per clip.
    #[serde(default)]
    pub removed: bdr_formats::edit::Removed,
    /// Traccia audio scelta per l'avvio; senza, si sceglie in base alle lingue.
    #[serde(default)]
    pub default_audio: Option<u16>,
    #[serde(default)]
    pub start_subtitle: StartSubtitle,
    /// Ricodifica il video di un MKV anche se si potrebbe copiare.
    #[serde(default)]
    pub force_reencode: bool,
    pub settings: Settings,
}

/// Lingue più comuni sui Blu-ray (ISO 639-2), con il nome in italiano.
pub const LANGUAGES: [(&str, &str); 44] = [
    ("ita", "Italiano"),
    ("eng", "Inglese"),
    ("fra", "Francese"),
    ("deu", "Tedesco"),
    ("spa", "Spagnolo"),
    ("por", "Portoghese"),
    ("nld", "Olandese"),
    ("dan", "Danese"),
    ("swe", "Svedese"),
    ("nor", "Norvegese"),
    ("fin", "Finlandese"),
    ("isl", "Islandese"),
    ("pol", "Polacco"),
    ("ces", "Ceco"),
    ("slk", "Slovacco"),
    ("hun", "Ungherese"),
    ("ron", "Rumeno"),
    ("bul", "Bulgaro"),
    ("hrv", "Croato"),
    ("srp", "Serbo"),
    ("slv", "Sloveno"),
    ("ell", "Greco"),
    ("tur", "Turco"),
    ("rus", "Russo"),
    ("ukr", "Ucraino"),
    ("est", "Estone"),
    ("lav", "Lettone"),
    ("lit", "Lituano"),
    ("heb", "Ebraico"),
    ("ara", "Arabo"),
    ("hin", "Hindi"),
    ("tha", "Thailandese"),
    ("vie", "Vietnamita"),
    ("ind", "Indonesiano"),
    ("msa", "Malese"),
    ("zho", "Cinese"),
    ("jpn", "Giapponese"),
    ("kor", "Coreano"),
    ("cat", "Catalano"),
    ("eus", "Basco"),
    ("glg", "Galiziano"),
    ("lat", "Latino"),
    ("gle", "Irlandese"),
    ("und", "Non indicata"),
];

/// Codici bibliografici usati da alcuni dischi al posto di quelli terminologici.
pub fn normalize_lang(code: &str) -> &str {
    match code {
        "fre" => "fra",
        "ger" => "deu",
        "dut" => "nld",
        "cze" => "ces",
        "slo" => "slk",
        "rum" => "ron",
        "gre" => "ell",
        "ice" => "isl",
        "chi" => "zho",
        "may" => "msa",
        "baq" => "eus",
        "scc" => "srp",
        "scr" => "hrv",
        other => other,
    }
}

pub fn lang_name(code: &str) -> &str {
    let c = normalize_lang(code);
    LANGUAGES
        .iter()
        .find(|(k, _)| *k == c)
        .map(|(_, n)| *n)
        .unwrap_or(code)
}

/// Sceglie quali tracce tenere secondo le lingue preferite.
/// `langs` sono le lingue delle tracce nell'ordine del disco.
pub fn pick_tracks(
    langs: &[Option<String>],
    wanted: &[String],
    keep_first: bool,
    one_per_lang: bool,
) -> Vec<bool> {
    let mut seen: Vec<&str> = Vec::new();
    langs
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let code = l.as_deref().map(normalize_lang).unwrap_or("und");
            let wanted_lang = wanted.iter().any(|w| w == code);
            let keep = (keep_first && i == 0) || wanted_lang;
            if !keep {
                return false;
            }
            if one_per_lang && seen.contains(&code) {
                return false;
            }
            seen.push(code);
            true
        })
        .collect()
}

/// Traccia audio con cui parte il film, tra quelle tenute: la prima nella lingua
/// preferita, o in mancanza la prima in assoluto. Restituisce la posizione.
pub fn pick_default(langs: &[Option<String>], wanted: &[String]) -> Option<usize> {
    wanted
        .iter()
        .find_map(|w| {
            langs
                .iter()
                .position(|l| l.as_deref().map(normalize_lang) == Some(w))
        })
        .or((!langs.is_empty()).then_some(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(v: &[&str]) -> Vec<Option<String>> {
        v.iter().map(|s| Some(s.to_string())).collect()
    }

    #[test]
    fn keeps_original_and_one_track_per_wanted_language() {
        let langs = l(&["eng", "eng", "ita", "ita", "fre", "ger"]);
        let wanted = vec!["ita".to_string(), "fra".to_string()];
        assert_eq!(
            pick_tracks(&langs, &wanted, true, true),
            [true, false, true, false, true, false]
        );
        assert_eq!(
            pick_tracks(&langs, &wanted, false, false),
            [false, false, true, true, true, false]
        );
    }

    #[test]
    fn film_starts_in_the_preferred_language() {
        let langs = l(&["fre", "fre", "ita"]);
        let wanted = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(pick_default(&langs, &wanted(&["ita", "fra"])), Some(2));
        assert_eq!(pick_default(&langs, &wanted(&["eng", "fra"])), Some(0));
        assert_eq!(pick_default(&langs, &[]), Some(0));
        assert_eq!(pick_default(&[], &wanted(&["ita"])), None);
    }

    #[test]
    fn start_subtitle_can_be_automatic_chosen_or_off() {
        use StartSubtitle::*;
        let kept = [
            (5, Some("ita"), false),
            (6, Some("fre"), true),
            (7, Some("ita"), true),
        ];
        assert_eq!(Auto.pick(&kept, Some("ita")), Some(7));
        assert_eq!(Auto.pick(&kept, Some("fra")), Some(6));
        assert_eq!(Auto.pick(&kept, Some("eng")), None);
        assert_eq!(Auto.pick(&[(8, None, true)], None), None);
        assert_eq!(Track(5).pick(&kept, Some("ita")), Some(5));
        // Tolta dal disco: non se ne accende un'altra al suo posto.
        assert_eq!(Track(9).pick(&kept, Some("ita")), None);
        assert_eq!(Off.pick(&kept, Some("ita")), None);
    }

    #[test]
    fn settings_roundtrip_and_defaults_for_missing_fields() {
        let s = Settings::default();
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap(), s);
        let partial: Settings = serde_json::from_str(r#"{"quality": 1}"#).unwrap();
        assert_eq!(partial.quality, 1);
        assert_eq!(partial.audio_langs, vec!["ita".to_string()]);
    }
}

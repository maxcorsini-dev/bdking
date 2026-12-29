//! Metadati HDR10 (mastering display e livelli di luce) letti con ffprobe,
//! da passare a x265 perché il video ricodificato resti HDR10 corretto.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HdrMeta {
    /// Stringa nel formato di x265: `G(x,y)B(x,y)R(x,y)WP(x,y)L(max,min)`.
    pub master_display: Option<String>,
    /// `MaxCLL,MaxFALL` in nit.
    pub max_cll: Option<String>,
}

/// Argomenti di ffprobe che leggono i metadati dal primo fotogramma del video.
pub fn ffprobe_args(input: &str, video_pid: u16) -> Vec<String> {
    ffprobe_stream_args(input, &format!("i:{video_pid:#x}"))
}

/// Come `ffprobe_args`, con il flusso indicato nel modo di FFmpeg.
pub fn ffprobe_stream_args(input: &str, stream: &str) -> Vec<String> {
    [
        "-v",
        "error",
        "-select_streams",
        stream,
        "-print_format",
        "json",
        "-show_frames",
        "-read_intervals",
        "%+#1",
        "-show_entries",
        "frame=side_data_list",
        input,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn ratio(v: &serde_json::Value) -> Option<f64> {
    let s = v.as_str()?;
    match s.split_once('/') {
        Some((n, d)) => {
            let (n, d): (f64, f64) = (n.trim().parse().ok()?, d.trim().parse().ok()?);
            (d != 0.0).then_some(n / d)
        }
        None => s.trim().parse().ok(),
    }
}

/// Interpreta l'uscita JSON di ffprobe. Restituisce `None` se il video non è HDR10.
pub fn parse_ffprobe(json: &str) -> Option<HdrMeta> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let side = v.get("frames")?.get(0)?.get("side_data_list")?.as_array()?;
    let mut meta = HdrMeta {
        master_display: None,
        max_cll: None,
    };
    for sd in side {
        match sd.get("side_data_type").and_then(|t| t.as_str()) {
            Some("Mastering display metadata") => {
                let c = |k: &str| ratio(sd.get(k)?).map(|x| (x * 50_000.0).round() as u64);
                let l = |k: &str| ratio(sd.get(k)?).map(|x| (x * 10_000.0).round() as u64);
                if let (
                    Some(gx),
                    Some(gy),
                    Some(bx),
                    Some(by),
                    Some(rx),
                    Some(ry),
                    Some(wx),
                    Some(wy),
                    Some(lmax),
                    Some(lmin),
                ) = (
                    c("green_x"),
                    c("green_y"),
                    c("blue_x"),
                    c("blue_y"),
                    c("red_x"),
                    c("red_y"),
                    c("white_point_x"),
                    c("white_point_y"),
                    l("max_luminance"),
                    l("min_luminance"),
                ) {
                    meta.master_display = Some(format!(
                        "G({gx},{gy})B({bx},{by})R({rx},{ry})WP({wx},{wy})L({lmax},{lmin})"
                    ));
                }
            }
            Some("Content light level metadata") => {
                let cll = sd.get("max_content").and_then(|x| x.as_u64());
                let fall = sd.get("max_average").and_then(|x| x.as_u64());
                if let (Some(a), Some(b)) = (cll, fall) {
                    meta.max_cll = Some(format!("{a},{b}"));
                }
            }
            _ => {}
        }
    }
    (meta.master_display.is_some() || meta.max_cll.is_some()).then_some(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_typical_uhd_metadata() {
        let json = r#"{"frames":[{"side_data_list":[
            {"side_data_type":"Mastering display metadata",
             "red_x":"34000/50000","red_y":"16000/50000",
             "green_x":"13250/50000","green_y":"34500/50000",
             "blue_x":"7500/50000","blue_y":"3000/50000",
             "white_point_x":"15635/50000","white_point_y":"16450/50000",
             "min_luminance":"50/10000","max_luminance":"10000000/10000"},
            {"side_data_type":"Content light level metadata","max_content":1000,"max_average":400}
        ]}]}"#;
        let m = parse_ffprobe(json).unwrap();
        assert_eq!(
            m.master_display.as_deref(),
            Some("G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50)")
        );
        assert_eq!(m.max_cll.as_deref(), Some("1000,400"));
    }

    #[test]
    fn sdr_has_no_metadata() {
        assert_eq!(parse_ffprobe(r#"{"frames":[{"side_data_list":[]}]}"#), None);
        assert_eq!(parse_ffprobe(r#"{"frames":[{}]}"#), None);
        assert_eq!(parse_ffprobe("non json"), None);
    }
}

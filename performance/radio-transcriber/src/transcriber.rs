//! Speech-to-text transcription of speech segments.

const KNOWN_ARTIFACT_TAGS: &[&str] = &[
    "[blank_audio]",
    "[music]",
    "[silence]",
    "[noise]",
    "[static]",
    "[sound]",
    "[tone]",
    "(static)",
    "(inaudible)",
    "(music)",
    "(silence)",
    "(noise)",
    "(beeping)",
    "(clicking)",
    "(radio static)",
];

/// Normalize whitespace and strip Whisper non-speech artifacts (e.g. `[BLANK_AUDIO]`,
/// `(static)`, pure `[...]`/`(...)` tags, or bare punctuation), returning an empty
/// string when no spoken content remains.
pub fn sanitize_transcript(raw: &str) -> String {
    let mut cleaned = strip_known_artifact_tags(raw);
    cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() || is_only_bracketed_tags(&cleaned) {
        return String::new();
    }
    if !cleaned.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    cleaned
}

fn strip_known_artifact_tags(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let mut out = String::with_capacity(raw.len());
    let mut idx = 0;

    while idx < raw.len() {
        let rest_lower = &lower[idx..];
        if let Some(tag) = KNOWN_ARTIFACT_TAGS
            .iter()
            .find(|&&tag| rest_lower.starts_with(tag))
        {
            out.push(' ');
            idx += tag.len();
            continue;
        }
        let ch = raw[idx..]
            .chars()
            .next()
            .expect("idx is on a char boundary");
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

fn is_only_bracketed_tags(s: &str) -> bool {
    let mut chars = s.chars().peekable();
    let mut saw_tag = false;

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() || ch.is_ascii_punctuation() && ch != '[' && ch != '(' {
            chars.next();
            continue;
        }
        let close = match ch {
            '[' => ']',
            '(' => ')',
            _ => return false,
        };
        chars.next();
        let mut closed = false;
        for inner in chars.by_ref() {
            if inner == close {
                closed = true;
                saw_tag = true;
                break;
            }
        }
        if !closed {
            return false;
        }
    }

    saw_tag
}

/// Compute mean token probability over finite values, clamped to `[0.0, 1.0]`.
pub fn average_token_probability(probs: &[f32]) -> f32 {
    let mut sum = 0.0_f64;
    let mut count = 0_usize;
    for &p in probs {
        if p.is_finite() {
            sum += p as f64;
            count += 1;
        }
    }
    if count == 0 {
        return 0.0;
    }
    ((sum / count as f64) as f32).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_transcript_filters_artifacts_and_preserves_dispatch_speech() {
        for artifact in [
            "",
            "   \t\n  ",
            "...",
            "- --",
            "[BLANK_AUDIO]",
            "  [blank_audio]  ",
            "[MUSIC]",
            "(static)",
            "(inaudible)",
            "[BLANK_AUDIO] (static)",
            "[applause]",
            "(beeping) [silence]",
            "[laughter] - (sighing)",
        ] {
            assert_eq!(
                sanitize_transcript(artifact),
                "",
                "expected artifact '{artifact}' to be filtered"
            );
        }

        assert_eq!(
            sanitize_transcript("  Engine   17   respond to   420  Main St.  "),
            "Engine 17 respond to 420 Main St."
        );
        assert_eq!(
            sanitize_transcript("[BLANK_AUDIO] Engine 17 responding (static)"),
            "Engine 17 responding"
        );
        assert_eq!(
            sanitize_transcript("Medic 4 (Code 3) responding 10-4"),
            "Medic 4 (Code 3) responding 10-4"
        );
    }

    #[test]
    fn average_token_probability_handles_empty_non_finite_and_clamping() {
        assert_eq!(average_token_probability(&[]), 0.0);
        assert_eq!(average_token_probability(&[f32::NAN, f32::INFINITY]), 0.0);
        assert!((average_token_probability(&[0.2, 0.4, f32::NAN, 0.9]) - 0.5).abs() < 1e-6);
        assert_eq!(average_token_probability(&[-0.5, -0.1]), 0.0);
        assert_eq!(average_token_probability(&[1.2, 1.4]), 1.0);
    }
}

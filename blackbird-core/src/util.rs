//! Formatting helpers shared by frontends.
/// Formats a number of seconds as "H:MM:SS", or "M:SS" when it is under an
/// hour. With `pad_first`, the first segment is zero-padded to two digits as
/// well (e.g. "01:01:01" or "01:01").
pub fn seconds_to_hms_string(seconds: u32, pad_first: bool) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let seconds = seconds % 60;
    let width = if pad_first { 2 } else { 1 };
    if hours > 0 {
        format!("{hours:0width$}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:0width$}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_seconds_to_hms_string_padded() {
        assert_eq!(seconds_to_hms_string(3661, true), "01:01:01");
        assert_eq!(seconds_to_hms_string(7323, true), "02:02:03");
        assert_eq!(seconds_to_hms_string(3600, true), "01:00:00");

        assert_eq!(seconds_to_hms_string(61, true), "01:01");
        assert_eq!(seconds_to_hms_string(123, true), "02:03");
        assert_eq!(seconds_to_hms_string(60, true), "01:00");

        assert_eq!(seconds_to_hms_string(0, true), "00:00");
        assert_eq!(seconds_to_hms_string(59, true), "00:59");
    }

    #[test]
    fn test_seconds_to_hms_string_unpadded() {
        assert_eq!(seconds_to_hms_string(3661, false), "1:01:01");
        assert_eq!(seconds_to_hms_string(7323, false), "2:02:03");
        assert_eq!(seconds_to_hms_string(3600, false), "1:00:00");

        assert_eq!(seconds_to_hms_string(61, false), "1:01");
        assert_eq!(seconds_to_hms_string(123, false), "2:03");
        assert_eq!(seconds_to_hms_string(60, false), "1:00");

        assert_eq!(seconds_to_hms_string(0, false), "0:00");
        assert_eq!(seconds_to_hms_string(59, false), "0:59");
    }
}

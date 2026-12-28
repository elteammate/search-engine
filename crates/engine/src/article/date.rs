//! YYYYMMDD as a comparable integer. Zero is reserved for missing metadata.
use super::invalid;
use std::io;

pub(super) fn parse(date: &str) -> io::Result<u32> {
    let invalid_date = || invalid("expected a calendar date in YYYY-MM-DD");
    let b = date.as_bytes();

    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !date.is_ascii() {
        return Err(invalid_date());
    }

    let digits = |s: &str| {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid_date());
        }
        s.parse::<u32>().map_err(|_| invalid_date())
    };

    let y = digits(&date[..4])?;
    let m = digits(&date[5..7])?;
    let d = digits(&date[8..])?;
    let leap = y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let days = match m {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return Err(invalid_date()),
    };

    if y == 0 || d == 0 || d > days {
        return Err(invalid_date());
    }

    Ok(y * 10000 + m * 100 + d)
}

pub(super) fn from_revision(timestamp: Option<&str>) -> io::Result<u32> {
    let Some(s) = timestamp else {
        return Ok(0);
    };

    // MediaWiki dump revisions have UTC times to whole seconds.
    let b = s.as_bytes();
    if b.len() != 20
        || !s.is_ascii()
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
        || [(11, 23), (14, 59), (17, 59)].iter().any(|&(i, max)| {
            !b[i..i + 2].iter().all(u8::is_ascii_digit)
                || (b[i] - b'0') * 10 + (b[i + 1] - b'0') > max
        })
    {
        return Err(invalid("invalid UTC dump revision timestamp"));
    }
    parse(&s[..10])
}

pub(super) fn format(day: u32) -> Option<String> {
    (day != 0).then(|| format!("{:04}-{:02}-{:02}", day / 10000, day / 100 % 100, day % 100))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar_is_strict_and_utc() {
        assert_eq!(from_revision(None).unwrap(), 0);
        assert_eq!(
            from_revision(Some("2024-02-29T23:59:59Z")).unwrap(),
            20240229
        );
        assert_eq!(format(parse("2000-02-29").unwrap()).unwrap(), "2000-02-29");

        for d in [
            "0000-01-01",
            "1900-02-29",
            "2023-02-29",
            "2025-04-31",
            "2024-00-01",
            "2024-12-00",
            "2024-+1-02",
            "2023-13-15",
            "🚲🚲🚲",
        ] {
            assert!(parse(d).is_err(), "{d}");
        }

        for d in [
            "2024-01-01",
            "2024-02-31T01:00:00Z",
            "2024-01-02T24:00:00Z",
            "2024-01-02T00:00:00+0100",
        ] {
            assert!(from_revision(Some(d)).is_err(), "{d}");
        }
    }
}

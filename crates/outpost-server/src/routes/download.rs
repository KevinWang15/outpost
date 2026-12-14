//! Browser downloads keep their ordinary URLs. Resolve one range at the file
//! store so resuming a large file never streams the prefix through the tunnel.
use crate::signed::encode_rfc5987_filename;
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use outpost_protocol::{files::SessionFile, machine::FileRange};
use std::ops::Range;

// Each publication gets a fresh immutable snapshot ID, even for the same name.
fn etag(id: &str) -> String {
    format!("\"{id}\"")
}

pub(super) fn requested(headers: &HeaderMap, id: &str) -> Option<FileRange> {
    if headers.get(header::IF_RANGE).is_some_and(|value| value != &etag(id)) {
        return None;
    }
    // Unknown units, malformed and multipart requests fall back to a full GET.
    let mut values = headers.get_all(header::RANGE).iter();
    let (unit, value) = values.next()?.to_str().ok()?.split_once('=')?;
    if values.next().is_some() || !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (start, end) = value.split_once('-')?;
    let number = |s: &str| {
        if s.starts_with('+') { None } else { s.parse::<u64>().ok() }
    };
    if start.is_empty() {
        return Some(FileRange::Suffix(number(end)?));
    }
    let start = number(start)?;
    let end = if end.is_empty() { None } else { Some(number(end)?.saturating_add(1)) };
    Some(FileRange::From { start, end })
}

pub(super) fn attachment(file: &SessionFile, range: Option<Range<u64>>, body: Body) -> Response {
    let mut response = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, etag(&file.id));
    let size = if let Some(bytes) = range {
        if bytes.is_empty() {
            return response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{}", file.size))
                .body(Body::empty())
                .unwrap();
        }
        response = response.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", bytes.start, bytes.end - 1, file.size),
        );
        bytes.end - bytes.start
    } else {
        file.size
    };
    let name = encode_rfc5987_filename(&file.name);
    response
        .header(header::CONTENT_TYPE, file.media_type.as_str())
        .header(header::CONTENT_LENGTH, size)
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename*=UTF-8''{name}"))
        .body(body)
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_single_byte_ranges_with_a_matching_validator_are_served() {
        let mut headers = HeaderMap::new();
        let id = "1234";
        for (value, expected) in [
            ("bytes=5-8", Some(5..9)),
            ("bytes=7-99", Some(7..10)),
            ("bytes=5-", Some(5..10)),
            ("bytes=10-", Some(10..10)),
            ("bytes=-2", Some(8..10)),
            ("bytes=-12", Some(0..10)),
            ("bytes=0-1,4-5", None),
            ("bytes=+3-4", None),
            ("items=1-4", None),
        ] {
            headers.insert(header::RANGE, value.parse().unwrap());
            assert_eq!(requested(&headers, id).map(|r| r.resolve(10)), expected);
        }
        headers.insert(header::RANGE, "bytes=0-".parse().unwrap());
        headers.insert(header::IF_RANGE, etag(id).parse().unwrap());
        assert!(requested(&headers, id).unwrap().resolve(0).is_empty());
        assert!(requested(&headers, "other").is_none());
        headers.append(header::RANGE, "bytes=3-6".parse().unwrap());
        assert!(requested(&headers, id).is_none());
    }
}

use std::io::Cursor;

use chrono::{FixedOffset, NaiveDateTime};

/// Human-readable metadata and an explicit privacy summary.
#[derive(Debug, Clone, Default)]
pub struct Metadata {
    pub fields: Vec<(String, String)>,
    export_fields: Vec<exif::Field>,
    pub captured_at: Option<i64>,
    pub camera: Option<String>,
    pub has_location: bool,
    pub has_exif: bool,
    pub orientation: Option<u32>,
}

/// Extracts EXIF from a bounded prefix; malformed or absent EXIF is an empty result.
#[must_use]
pub fn inspect(bytes: &[u8]) -> Metadata {
    parse(bytes, true)
}

/// Discovery needs capture facts but no formatted fields or export data.
pub(crate) fn summary(bytes: &[u8]) -> Metadata {
    parse(bytes, false)
}

fn parse(bytes: &[u8], details: bool) -> Metadata {
    let bounded = &bytes[..bytes.len().min(4 * 1024 * 1024)];
    let Ok(exif) = exif::Reader::new().read_from_container(&mut Cursor::new(bounded)) else {
        return Metadata::default();
    };
    let mut metadata = Metadata {
        has_exif: true,
        ..Default::default()
    };
    let mut date_time_original = None;
    let mut date_time = None;
    let mut offset_original = None;
    let mut offset_digitized = None;
    let mut offset_time = None;
    for field in exif.fields() {
        if details && field.ifd_num == exif::In::PRIMARY && field.tag != exif::Tag::MakerNote {
            metadata.export_fields.push(field.clone());
        }
        if details && metadata.fields.len() < 128 {
            let value = field.display_value().with_unit(&exif).to_string();
            metadata
                .fields
                .push((field.tag.to_string(), value.chars().take(500).collect()));
        }
        if matches!(
            field.tag,
            exif::Tag::GPSLatitude | exif::Tag::GPSLongitude | exif::Tag::GPSAltitude
        ) {
            metadata.has_location = true;
        }
        if field.tag == exif::Tag::Model {
            metadata.camera = ascii_value(&field.value);
        }
        if field.tag == exif::Tag::Orientation {
            metadata.orientation = field.value.get_uint(0);
        }
        if field.ifd_num == exif::In::PRIMARY {
            match field.tag {
                exif::Tag::DateTimeOriginal if date_time_original.is_none() => {
                    date_time_original = parse_exif_datetime(&field.value);
                }
                exif::Tag::DateTime if date_time.is_none() => {
                    date_time = parse_exif_datetime(&field.value);
                }
                exif::Tag::OffsetTimeOriginal if offset_original.is_none() => {
                    offset_original = ascii_value(&field.value)
                        .as_deref()
                        .and_then(parse_exif_offset);
                }
                exif::Tag::OffsetTimeDigitized if offset_digitized.is_none() => {
                    offset_digitized = ascii_value(&field.value)
                        .as_deref()
                        .and_then(parse_exif_offset);
                }
                exif::Tag::OffsetTime if offset_time.is_none() => {
                    offset_time = ascii_value(&field.value)
                        .as_deref()
                        .and_then(parse_exif_offset);
                }
                _ => {}
            }
        }
    }
    let capture = if let Some(naive) = date_time_original {
        Some((naive, offset_original.or(offset_digitized).or(offset_time)))
    } else {
        date_time.map(|naive| (naive, offset_time.or(offset_original).or(offset_digitized)))
    };
    metadata.captured_at = capture.and_then(|(naive, offset)| match offset {
        Some(offset) => naive
            .and_local_timezone(offset)
            .single()
            .map(|dt| dt.timestamp()),
        None => Some(naive.and_utc().timestamp()),
    });
    metadata
}

/// Encodes retained EXIF with baked orientation and updated output dimensions.
///
/// # Errors
/// Returns an EXIF serialization error for unsupported fields.
pub fn encode_for_export(
    metadata: &Metadata,
    dimensions: (u32, u32),
) -> Result<Option<Vec<u8>>, exif::Error> {
    if metadata.export_fields.is_empty() {
        return Ok(None);
    }
    let mut fields = metadata.export_fields.clone();
    fields.retain(|field| {
        !matches!(
            field.tag,
            exif::Tag::Orientation
                | exif::Tag::ImageWidth
                | exif::Tag::ImageLength
                | exif::Tag::PixelXDimension
                | exif::Tag::PixelYDimension
        )
    });
    for (tag, value) in [
        (exif::Tag::Orientation, 1),
        (exif::Tag::PixelXDimension, dimensions.0),
        (exif::Tag::PixelYDimension, dimensions.1),
    ] {
        fields.push(exif::Field {
            tag,
            ifd_num: exif::In::PRIMARY,
            value: if tag == exif::Tag::Orientation {
                exif::Value::Short(vec![1])
            } else {
                exif::Value::Long(vec![value])
            },
        });
    }
    let mut writer = exif::experimental::Writer::new();
    for field in &fields {
        writer.push_field(field);
    }
    let mut bytes = Cursor::new(Vec::new());
    writer.write(&mut bytes, true)?;
    Ok(Some(bytes.into_inner()))
}

fn parse_exif_datetime(value: &exif::Value) -> Option<NaiveDateTime> {
    ascii_value(value)
        .and_then(|date| NaiveDateTime::parse_from_str(&date, "%Y:%m:%d %H:%M:%S").ok())
}

fn parse_exif_offset(raw: &str) -> Option<FixedOffset> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("z") {
        return FixedOffset::east_opt(0);
    }
    let (sign, rest) = match trimmed.as_bytes().first().copied()? {
        b'+' => (1i32, &trimmed[1..]),
        b'-' => (-1i32, &trimmed[1..]),
        _ => return None,
    };
    let (hours, minutes) = if let Some((h, m)) = rest.split_once(':') {
        if h.len() != 2 || m.len() != 2 {
            return None;
        }
        (h, m)
    } else if rest.len() == 4 {
        (&rest[..2], &rest[2..])
    } else {
        return None;
    };
    if !hours.bytes().all(|b| b.is_ascii_digit()) || !minutes.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = hours.parse().ok()?;
    let minutes: i32 = minutes.parse().ok()?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))
}

fn ascii_value(value: &exif::Value) -> Option<String> {
    if let exif::Value::Ascii(values) = value {
        values.first().map(|bytes| {
            String::from_utf8_lossy(bytes)
                .trim_end_matches('\0')
                .trim()
                .chars()
                .take(500)
                .collect()
        })
    } else {
        None
    }
}

use crate::decode::RawFile;
use exif::{Context, Field, In, Tag, Value};
use rawler::formats::tiff::{Rational, SRational};
use stackrr_io::Metadata;

/// Camera, lens and exposure tags of a raw file in the form written to TIFF, PNG and JPEG results.
pub fn metadata(raw: &RawFile) -> Option<Metadata> {
    let e = &raw.metadata.exif;
    let mut fields = Vec::new();
    let mut put = |ctx: Context, tag: u16, value: Option<Value>| {
        if let Some(value) = value {
            fields.push(Field { tag: Tag(ctx, tag), ifd_num: In::PRIMARY, value });
        }
    };
    let ascii = |s: Option<&str>| s.filter(|s| !s.is_empty()).map(|s| Value::Ascii(vec![s.as_bytes().to_vec()]));
    let rat = |r: &Option<Rational>| r.map(|r| Value::Rational(vec![exif::Rational { num: r.n, denom: r.d }]));
    let srat = |r: &Option<SRational>| r.map(|r| Value::SRational(vec![exif::SRational { num: r.n, denom: r.d }]));
    let short = |v: Option<u16>| v.map(|v| Value::Short(vec![v]));

    put(Context::Tiff, 0x010f, ascii(Some(&raw.metadata.make)));
    put(Context::Tiff, 0x0110, ascii(Some(&raw.metadata.model)));
    put(Context::Tiff, 0x0132, ascii(e.modify_date.as_deref()));
    put(Context::Tiff, 0x013b, ascii(e.artist.as_deref()));
    put(Context::Tiff, 0x8298, ascii(e.copyright.as_deref()));
    put(Context::Exif, 0x829a, rat(&e.exposure_time));
    put(Context::Exif, 0x829d, rat(&e.fnumber));
    put(Context::Exif, 0x8822, short(e.exposure_program));
    put(Context::Exif, 0x8827, short(e.iso_speed_ratings));
    put(Context::Exif, 0x9000, Some(Value::Undefined(b"0231".to_vec(), 0)));
    put(Context::Exif, 0x9003, ascii(e.date_time_original.as_deref()));
    put(Context::Exif, 0x9004, ascii(e.create_date.as_deref()));
    put(Context::Exif, 0x9010, ascii(e.offset_time.as_deref()));
    put(Context::Exif, 0x9011, ascii(e.offset_time_original.as_deref()));
    put(Context::Exif, 0x9204, srat(&e.exposure_bias));
    put(Context::Exif, 0x9205, rat(&e.max_aperture_value));
    put(Context::Exif, 0x9207, short(e.metering_mode));
    put(Context::Exif, 0x9208, short(e.light_source));
    put(Context::Exif, 0x9209, short(e.flash));
    put(Context::Exif, 0x920a, rat(&e.focal_length));
    put(Context::Exif, 0x9291, ascii(e.sub_sec_time_original.as_deref()));
    put(Context::Exif, 0xa000, Some(Value::Undefined(b"0100".to_vec(), 0)));
    put(Context::Exif, 0xa001, Some(Value::Short(vec![1])));
    put(Context::Exif, 0xa402, short(e.exposure_mode));
    put(Context::Exif, 0xa403, short(e.white_balance));
    put(Context::Exif, 0xa406, short(e.scene_capture_type));
    put(Context::Exif, 0xa431, ascii(e.serial_number.as_deref()));
    put(Context::Exif, 0xa432, e.lens_spec.map(|s| Value::Rational(s.iter().map(|r| exif::Rational { num: r.n, denom: r.d }).collect())));
    put(Context::Exif, 0xa433, ascii(e.lens_make.as_deref()));
    put(Context::Exif, 0xa434, ascii(e.lens_model.as_deref()));
    put(Context::Exif, 0xa435, ascii(e.lens_serial_number.as_deref()));
    Metadata::from_fields(fields)
}

use exif::{Context, Field, In, Tag, Value};
use std::io::{BufReader, Cursor};
use std::path::Path;

/// Camera, lens and exposure tags of a source file, carried over to stacked results.
#[derive(Clone, Debug)]
pub struct Metadata {
    fields: Vec<Field>,
}

const IFD0: &[u16] = &[0x010f, 0x0110, 0x0132, 0x013b, 0x8298];
const SKIPPED_EXIF: &[u16] = &[0x927c, 0xa002, 0xa003, 0xa005];

fn kept(f: &Field) -> bool {
    if f.ifd_num != In::PRIMARY || matches!(f.value, Value::Unknown(..)) {
        return false;
    }
    match f.tag.context() {
        Context::Tiff => IFD0.contains(&f.tag.number()),
        Context::Exif => !SKIPPED_EXIF.contains(&f.tag.number()),
        _ => false,
    }
}

pub fn read_metadata(path: &Path) -> Option<Metadata> {
    let file = std::fs::File::open(path).ok()?;
    let exif = exif::Reader::new().read_from_container(&mut BufReader::new(file)).ok()?;
    Metadata::from_fields(exif.fields().cloned().collect())
}

impl Metadata {
    /// Keeps the fields that are carried over; `None` if nothing is left.
    pub fn from_fields(fields: Vec<Field>) -> Option<Self> {
        let fields: Vec<Field> = fields.into_iter().filter(kept).collect();
        (!fields.is_empty()).then_some(Self { fields })
    }

    pub fn get(&self, tag: Tag) -> Option<String> {
        self.fields.iter().find(|f| f.tag == tag).map(|f| f.display_value().to_string())
    }

    /// `DateTimeOriginal` (or `DateTimeDigitized`) with sub-seconds, in a form that sorts
    /// chronologically.
    pub fn capture_time(&self) -> Option<String> {
        let ascii = |tag: Tag| match self.fields.iter().find(|f| f.tag == tag).map(|f| &f.value) {
            Some(Value::Ascii(v)) => v.first().map(|s| String::from_utf8_lossy(s).trim().to_string()).filter(|s| !s.is_empty()),
            _ => None,
        };
        let (date, sub) = match ascii(Tag::DateTimeOriginal) {
            Some(d) => (d, ascii(Tag::SubSecTimeOriginal)),
            None => (ascii(Tag::DateTimeDigitized)?, ascii(Tag::SubSecTimeDigitized)),
        };
        let sub = sub.unwrap_or_default();
        let digits: String = sub.chars().filter(char::is_ascii_digit).chain(std::iter::repeat('0')).take(6).collect();
        Some(format!("{date}.{digits}"))
    }

    pub(crate) fn ifd0(&self) -> impl Iterator<Item = &Field> {
        self.fields.iter().filter(|f| f.tag.context() == Context::Tiff)
    }

    pub(crate) fn exif(&self) -> impl Iterator<Item = &Field> {
        self.fields.iter().filter(|f| f.tag.context() == Context::Exif)
    }

    /// The tags as an EXIF block (TIFF structure) for a JPEG or PNG result of `w` by `h` pixels,
    /// with the tags a JPEG EXIF block requires.
    pub fn blob(&self, w: u32, h: u32, jpeg: bool) -> Option<Vec<u8>> {
        let mut fields = self.fields.clone();
        let mut add = |ctx: Context, tag: u16, value: Value| fields.push(Field { tag: Tag(ctx, tag), ifd_num: In::PRIMARY, value });
        add(Context::Exif, 0xa002, Value::Long(vec![w]));
        add(Context::Exif, 0xa003, Value::Long(vec![h]));
        if jpeg {
            add(Context::Exif, 0x9101, Value::Undefined(vec![1, 2, 3, 0], 0));
            add(Context::Tiff, 0x0213, Value::Short(vec![1]));
        }
        let mut writer = exif::experimental::Writer::new();
        for f in &fields {
            writer.push_field(f);
        }
        let mut out = Cursor::new(Vec::new());
        writer.write(&mut out, true).ok()?;
        Some(out.into_inner())
    }
}

/// TIFF field type and little-endian bytes of a value.
pub(crate) fn encode(v: &Value) -> Option<(tiff::tags::Type, Vec<u8>)> {
    use tiff::tags::Type;
    Some(match v {
        Value::Byte(b) => (Type::BYTE, b.clone()),
        Value::Ascii(s) => (Type::ASCII, s.iter().flat_map(|x| x.iter().copied().chain([0])).collect()),
        Value::Short(s) => (Type::SHORT, s.iter().flat_map(|x| x.to_le_bytes()).collect()),
        Value::Long(l) => (Type::LONG, l.iter().flat_map(|x| x.to_le_bytes()).collect()),
        Value::Rational(r) => (Type::RATIONAL, r.iter().flat_map(|x| [x.num, x.denom]).flat_map(u32::to_le_bytes).collect()),
        Value::SByte(b) => (Type::SBYTE, b.iter().map(|x| *x as u8).collect()),
        Value::Undefined(b, _) => (Type::UNDEFINED, b.clone()),
        Value::SShort(s) => (Type::SSHORT, s.iter().flat_map(|x| x.to_le_bytes()).collect()),
        Value::SLong(l) => (Type::SLONG, l.iter().flat_map(|x| x.to_le_bytes()).collect()),
        Value::SRational(r) => (Type::SRATIONAL, r.iter().flat_map(|x| [x.num, x.denom]).flat_map(i32::to_le_bytes).collect()),
        Value::Float(f) => (Type::FLOAT, f.iter().flat_map(|x| x.to_le_bytes()).collect()),
        Value::Double(d) => (Type::DOUBLE, d.iter().flat_map(|x| x.to_le_bytes()).collect()),
        Value::Unknown(..) => return None,
    })
}

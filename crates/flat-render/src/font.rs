use crate::{renderer::LayerRegion, Frame};
use fontdb::{Database, ID};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex, OnceLock},
};
use swash::{
    scale::{
        image::{Content, Image},
        Render, ScaleContext, Source, StrikeWith,
    },
    shape::ShapeContext,
    text::Codepoint,
    CacheKey, FontRef,
};
use unicode_segmentation::UnicodeSegmentation;

/// Built-in 5x7 bitmap font. Each glyph is 7 rows of 5-bit masks (MSB = leftmost pixel).
pub fn glyph_rows(ch: char) -> [u8; 7] {
    let up = ch.to_ascii_uppercase();
    match up {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0F, 0x10, 0x10, 0x10, 0x10, 0x10, 0x0F],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0F, 0x10, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x1F],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x0C, 0x04, 0x08],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        ';' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        '\\' => [0x10, 0x10, 0x08, 0x04, 0x02, 0x01, 0x01],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '%' => [0x19, 0x19, 0x02, 0x04, 0x08, 0x13, 0x13],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '{' => [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02],
        '}' => [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08],
        '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '"' => [0x0A, 0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
        '$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
        '^' => [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        '`' => [0x08, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}

pub fn text_width(text: &str, scale: u32) -> u32 {
    let scale = scale.max(1);
    let mut max_cols = 0usize;
    for line in text.lines() {
        let cols = line.chars().count();
        if cols > max_cols {
            max_cols = cols;
        }
    }
    if max_cols == 0 {
        0
    } else {
        (max_cols as u32 * 6 - 1) * scale
    }
}

pub fn text_height(text: &str, scale: u32) -> u32 {
    let scale = scale.max(1);
    let lines = text.lines().count().max(1) as u32;
    lines * 8 * scale
}

const JAPANESE: &[&str] = &[
    "Yu Gothic",
    "Meiryo",
    "BIZ UDPGothic",
    "Noto Sans CJK JP",
    "Noto Sans JP",
    "MS Gothic",
    "MS PGothic",
    "IPAexGothic",
    "IPAGothic",
    "VL Gothic",
    "TakaoGothic",
    "Source Han Sans JP",
    "Noto Serif CJK JP",
    "Yu Mincho",
    "Unifont-JP",
];
const SANS: &[&str] = &[
    "Segoe UI",
    "Arial",
    "Noto Sans",
    "DejaVu Sans",
    "Liberation Sans",
    "Segoe UI Emoji",
    "Noto Color Emoji",
    "Noto Sans Symbols 2",
    "Unifont",
];

struct Index {
    db: Database,
    names: BTreeMap<String, String>,
    aliases: HashMap<String, ID>,
    fallback: Vec<ID>,
}

impl Index {
    fn new(db: Database) -> Self {
        let mut names = BTreeMap::new();
        let mut aliases = HashMap::new();
        let mut faces: Vec<_> = db.faces().collect();
        faces.sort_by_key(|f| {
            (
                f.style != fontdb::Style::Normal,
                f.weight.0.abs_diff(400),
                f.stretch != fontdb::Stretch::Normal,
                &f.post_script_name,
            )
        });
        let mut scale = ScaleContext::new();
        let mut japanese = Vec::new();
        for face in faces {
            let Some((name, _)) = face.families.first() else {
                continue;
            };
            let key = name.to_lowercase();
            if names.contains_key(&key)
                || name.trim().is_empty()
                || name.chars().count() > 128
                || name.chars().any(char::is_control)
            {
                continue;
            }
            let usable = db.with_face_data(face.id, |bytes, index| {
                FontRef::from_index(bytes, index as usize).is_some_and(|font| {
                    if bytes.len() > FACE_BYTES {
                        return false;
                    }
                    let scaler = scale.builder(font).build();
                    let usable = scaler.has_outlines()
                        || scaler.has_color_outlines()
                        || scaler.has_bitmaps()
                        || scaler.has_color_bitmaps();
                    let map = font.charmap();
                    if usable && ['あ', 'カ', '配', '信'].iter().all(|&ch| map.map(ch) != 0) {
                        japanese.push(face.id);
                    }
                    usable
                })
            });
            if usable != Some(true) {
                continue;
            }
            names.insert(key, name.clone());
            for (alias, _) in &face.families {
                aliases.entry(alias.to_lowercase()).or_insert(face.id);
            }
        }
        let mut fallback = Vec::new();
        let lookup = |name: &&str| aliases.get(&name.to_lowercase()).copied();
        // Additional regional faces cover installations with vendor-specific family names.
        for id in JAPANESE
            .iter()
            .filter_map(lookup)
            .chain(japanese.into_iter().take(4))
            .chain(SANS.iter().filter_map(lookup))
        {
            if !fallback.contains(&id) {
                fallback.push(id);
            }
        }
        if let Some(id) = db.query(&fontdb::Query {
            families: &[fontdb::Family::SansSerif],
            ..Default::default()
        }) {
            if !fallback.contains(&id) {
                fallback.push(id);
            }
        }
        Self {
            db,
            names,
            aliases,
            fallback,
        }
    }
}

// fontdb covers the standard machine and user directories. Registrations can
// also point at local files outside those directories.
#[cfg(windows)]
fn load_registered_fonts(db: &mut Database) {
    use std::{
        collections::HashSet,
        ffi::OsString,
        path::{Component, PathBuf, Prefix},
    };
    use winreg::{
        enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
        types::FromRegValue,
        RegKey,
    };

    let mut seen: HashSet<PathBuf> = db
        .faces()
        .filter_map(|face| match &face.source {
            fontdb::Source::File(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let Ok(key) =
            RegKey::predef(root).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts")
        else {
            continue;
        };
        for (_, value) in key.enum_values().flatten() {
            let Ok(raw) = OsString::from_reg_value(&value) else {
                continue;
            };
            let path = PathBuf::from(raw);
            if path.is_absolute()
                && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
                && seen.insert(path.clone())
            {
                let _ = db.load_font_file(path);
            }
        }
    }
}

fn index() -> &'static Index {
    static INDEX: OnceLock<Index> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut db = Database::new();
        db.load_system_fonts();
        #[cfg(windows)]
        load_registered_fonts(&mut db);
        Index::new(db)
    })
}

pub fn list_system_font_families() -> Vec<String> {
    index().names.values().cloned().collect()
}

const FACE_BYTES: usize = 96 << 20;
const IMAGE_BYTES: usize = 32 << 20;
const MAX_CHARS: usize = 4096;

struct Face {
    data: Vec<u8>,
    offset: u32,
    key: CacheKey,
}

impl Face {
    fn font(&self) -> FontRef<'_> {
        FontRef {
            data: &self.data,
            offset: self.offset,
            key: self.key,
        }
    }
}

#[derive(PartialEq, Eq)]
struct Request<'a> {
    text: &'a str,
    family: Option<ID>,
    size: u32,
    // Upper bounds in layer space. A cropped buffer never shifts the baseline.
    right: u32,
    bottom: u32,
}

struct Layout {
    text: String,
    family: Option<ID>,
    size: u32,
    right: u32,
    bottom: u32,
    pixels: usize,
    items: Vec<(i32, i32, Ink)>,
}

enum Ink {
    Glyph(Arc<Image>),
    Bitmap(char, u32),
}

fn is_ignorable_char(ch: char) -> bool {
    // Unicode Default_Ignorable_Code_Point excludes visible format characters.
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFF8}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

// Keep fallback coverage independent of both face eviction limits. At most
// 136 KiB per fallback, usually much less for fonts confined to the BMP.
struct Coverage(Vec<u64>);

impl Coverage {
    fn new(font: FontRef<'_>) -> Self {
        let map = font.charmap();
        let mut bits = vec![0; 4];
        map.enumerate(|cp, _| {
            if cp <= char::MAX as u32 {
                let word = cp as usize / 64;
                if word >= bits.len() {
                    bits.resize(word + 1, 0);
                }
                bits[word] |= 1 << (cp % 64);
            }
        });
        // Symbol fonts can remap Latin-1 through the private-use area.
        for cp in 0..=255u32 {
            if map.map(cp) != 0 {
                bits[cp as usize / 64] |= 1 << (cp % 64);
            }
        }
        Self(bits)
    }

    fn contains(&self, ch: char) -> bool {
        self.0
            .get(ch as usize / 64)
            .is_some_and(|word| word & (1 << (ch as u32 % 64)) != 0)
    }

    fn may_cover_cluster(&self, cluster: &str) -> bool {
        let covered = |ch| self.contains(ch) || is_ignorable_char(ch);
        if cluster.chars().all(covered) {
            return true;
        }
        // Swash only decomposes clusters with more than one scalar.
        if cluster.chars().take(2).count() < 2 {
            return false;
        }
        let decomposed = cluster.chars().flat_map(Codepoint::decompose);
        if decomposed.clone().all(covered) {
            return true;
        }

        // As in swash, compose adjacent decomposed scalars and check each result.
        let mut parts = decomposed.peekable();
        while let Some(mut current) = parts.next() {
            while let Some(composed) = parts.peek().and_then(|&next| char::compose(current, next)) {
                current = composed;
                parts.next();
            }
            if !covered(current) {
                return false;
            }
        }
        true
    }
}

#[derive(Default)]
struct Cache {
    coverage: HashMap<ID, Coverage>,
    faces: VecDeque<(ID, Arc<Face>)>,
    layouts: VecDeque<Arc<Layout>>,
    #[cfg(test)]
    reads: usize,
    #[cfg(test)]
    rasters: usize,
}

impl Cache {
    fn face(&mut self, db: &Database, id: ID) -> Option<Arc<Face>> {
        if let Some(i) = self.faces.iter().position(|(key, _)| *key == id) {
            let entry = self.faces.remove(i)?;
            let face = entry.1.clone();
            self.faces.push_front(entry);
            return Some(face);
        }
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let face = db.with_face_data(id, |data, idx| {
            if data.len() > FACE_BYTES {
                return None;
            }
            let font = FontRef::from_index(data, idx as usize)?;
            Some(Arc::new(Face {
                data: data.to_vec(),
                offset: font.offset,
                key: font.key,
            }))
        })??;
        while self.faces.len() >= 24
            || self.faces.iter().map(|(_, f)| f.data.len()).sum::<usize>() + face.data.len()
                > FACE_BYTES
        {
            self.faces.pop_back();
        }
        self.faces.push_front((id, face.clone()));
        Some(face)
    }

    fn layout(&mut self, index: &Index, request: Request<'_>) -> Arc<Layout> {
        let Request {
            text,
            family,
            size,
            right,
            bottom,
        } = request;
        if let Some(i) = self.layouts.iter().position(|l| {
            l.family == family
                && l.size == size
                && l.right == right
                && l.bottom == bottom
                && l.text == text
        }) {
            let hit = self.layouts.remove(i).unwrap();
            self.layouts.push_front(hit.clone());
            return hit;
        }
        let mut layout = Layout {
            text: text.to_owned(),
            family,
            size,
            right,
            bottom,
            pixels: 0,
            items: Vec::new(),
        };
        let px = f32::from_bits(size);
        let mut shape = ShapeContext::new();
        let mut scale = ScaleContext::new();
        // Images belong to their layout. Repeated letters share a mask and eviction
        // releases the entire working set without invalidating an in-flight paint.
        let mut images = HashMap::new();
        let mut baseline = 2.0 + px;
        let mut resolved = HashMap::new();
        'lines: for line in text.split('\n') {
            if baseline - px > bottom as f32 {
                break;
            }
            let mut x = 2.0;
            let mut clusters = line.grapheme_indices(true);
            'clusters: while let Some((offset, cluster)) = clusters.next() {
                if x > right as f32 + px {
                    break;
                }
                let ch = cluster.chars().next().unwrap();
                if ch == '\t' {
                    x += 2.0 * px;
                    continue;
                }
                if cluster.chars().all(is_ignorable_char) {
                    continue;
                }
                let candidates = family.into_iter().chain(
                    index
                        .fallback
                        .iter()
                        .copied()
                        .filter(|id| Some(*id) != family),
                );
                let previous = resolved.get(cluster).copied();
                for id in candidates.filter(|id| previous.is_none_or(|hit| hit == Some(*id))) {
                    if self
                        .coverage
                        .get(&id)
                        .is_some_and(|map| !map.may_cover_cluster(cluster))
                    {
                        continue;
                    }
                    let Some(face) = self.face(&index.db, id) else {
                        continue;
                    };
                    let font = face.font();
                    if index.fallback.contains(&id) {
                        self.coverage
                            .entry(id)
                            .or_insert_with(|| Coverage::new(font));
                    }
                    // Shape adjacent Latin letters together for kerning and ligatures.
                    // Never skip the preferred face for a later grapheme in the run.
                    let mut run = cluster;
                    let mut next = clusters.clone();
                    if cluster.is_ascii()
                        && ch.is_ascii_alphabetic()
                        && Some(id) == family.or_else(|| index.fallback.first().copied())
                    {
                        let map = font.charmap();
                        if map.map(ch) != 0 {
                            for (at, part) in clusters.clone().take(31) {
                                if !part.is_ascii()
                                    || !part.as_bytes()[0].is_ascii_alphabetic()
                                    || map.map(part.as_bytes()[0] as char) == 0
                                {
                                    break;
                                }
                                run = &line[offset..at + part.len()];
                                next.next();
                            }
                        }
                    }
                    let mut shape_run = |text: &str| {
                        let mut shaper = shape.builder(font).script(ch.script()).size(px).build();
                        shaper.add_str(text);
                        let mut glyphs = Vec::new();
                        shaper.shape_with(|c| glyphs.extend_from_slice(c.glyphs));
                        glyphs
                    };
                    let mut glyphs = shape_run(run);
                    if glyphs.is_empty() || glyphs.iter().any(|g| g.id == 0) {
                        let map = font.charmap();
                        let unmapped_ignorable = |c| is_ignorable_char(c) && map.map(c) == 0;
                        if run.chars().any(unmapped_ignorable) {
                            let filtered: String =
                                run.chars().filter(|&c| !unmapped_ignorable(c)).collect();
                            if !filtered.is_empty() {
                                glyphs = shape_run(&filtered);
                            }
                        }
                    }
                    if glyphs.is_empty() || glyphs.iter().any(|g| g.id == 0) {
                        continue;
                    }
                    let start = layout.items.len();
                    let mut pen = x;
                    for g in glyphs {
                        if pen > right as f32 + px {
                            break;
                        }
                        let gx = pen + g.x;
                        let phase = (gx.rem_euclid(1.0) * 4.0) as u8;
                        let image = images.entry((id, g.id, phase)).or_insert_with(|| {
                            #[cfg(test)]
                            {
                                self.rasters += 1;
                            }
                            let mut scaler = scale.builder(font).size(px).build();
                            Render::new(&[
                                Source::ColorOutline(0),
                                Source::ColorBitmap(StrikeWith::BestFit),
                                Source::Outline,
                                Source::Bitmap(StrikeWith::BestFit),
                            ])
                            .offset(swash::zeno::Vector::new(phase as f32 / 4.0, 0.0))
                            .render(&mut scaler, g.id)
                            .map(|img| {
                                layout.pixels += img.data.len();
                                Arc::new(img)
                            })
                        });
                        if layout.pixels > IMAGE_BYTES {
                            break 'lines;
                        }
                        if let Some(img) = image {
                            layout.items.push((
                                gx.floor() as i32,
                                (baseline - g.y).round() as i32,
                                Ink::Glyph(img.clone()),
                            ));
                        } else if !ch.is_whitespace() {
                            layout.items.truncate(start);
                            break;
                        }
                        pen += g.advance;
                    }
                    if layout.items.len() > start || ch.is_whitespace() {
                        x = pen;
                        clusters = next;
                        resolved.insert(cluster, Some(id));
                        continue 'clusters;
                    }
                }
                resolved.insert(cluster, None);
                let s = (px / 8.0).round().max(1.0) as u32;
                layout.items.push((
                    x.round() as i32,
                    baseline.round() as i32,
                    Ink::Bitmap(ch, s),
                ));
                x += (6 * s) as f32;
            }
            baseline += px * 1.25;
        }
        layout.pixels = layout.pixels.min(IMAGE_BYTES);
        while self.layouts.len() >= 32
            || self.layouts.iter().map(|l| l.pixels).sum::<usize>() + layout.pixels > IMAGE_BYTES
        {
            self.layouts.pop_back();
        }
        let layout = Arc::new(layout);
        self.layouts.push_front(layout.clone());
        layout
    }
}

pub(crate) fn paint(
    frame: &mut Frame,
    region: LayerRegion,
    text: &str,
    family: Option<&str>,
    size: f32,
    color: [u8; 4],
) {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    if text.is_empty() || color[3] == 0 {
        return;
    }
    let index = index();
    let end = text
        .char_indices()
        .nth(MAX_CHARS)
        .map_or(text.len(), |(i, _)| i);
    let request = Request {
        text: &text[..end],
        family: family.and_then(|s| index.aliases.get(&s.to_lowercase()).copied()),
        size: (if size.is_finite() {
            size.clamp(1., 1024.)
        } else {
            32.
        })
        .to_bits(),
        right: region.x0.saturating_add(frame.width),
        bottom: region.y0.saturating_add(frame.height),
    };
    let layout = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .layout(index, request);
    for (x, y, ink) in &layout.items {
        let x = i64::from(*x) - i64::from(region.x0);
        let y = i64::from(*y) - i64::from(region.y0);
        match ink {
            Ink::Bitmap(ch, s) => {
                let top = y - i64::from(7 * s);
                if x < i64::from(frame.width)
                    && top < i64::from(frame.height)
                    && x + i64::from(5 * s) > 0
                    && y > 0
                {
                    frame.draw_text(
                        ch.encode_utf8(&mut [0; 4]),
                        x as i32,
                        top as i32,
                        *s,
                        color,
                        1.0,
                    );
                }
            }
            Ink::Glyph(img) => {
                let p = img.placement;
                let left = x + i64::from(p.left);
                let top = y - i64::from(p.top);
                for row in (-top).max(0)..i64::from(p.height).min(i64::from(frame.height) - top) {
                    for col in (-left).max(0)..i64::from(p.width).min(i64::from(frame.width) - left)
                    {
                        let i = (row * i64::from(p.width) + col) as usize;
                        let (rgba, alpha) = match img.content {
                            Content::Mask => (color, img.data[i]),
                            _ => (
                                [
                                    img.data[i * 4],
                                    img.data[i * 4 + 1],
                                    img.data[i * 4 + 2],
                                    color[3],
                                ],
                                img.data[i * 4 + 3],
                            ),
                        };
                        if alpha != 0 {
                            frame.blend_pixel(
                                (left + col) as i32,
                                (top + row) as i32,
                                rgba,
                                alpha as f32 / 255.,
                            );
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(text: &str) -> Request<'_> {
        Request {
            text,
            family: None,
            size: 30f32.to_bits(),
            right: 960,
            bottom: 96,
        }
    }

    fn mock_face(name: &str, stretch: fontdb::Stretch, ch: char) -> fontdb::FaceInfo {
        // Minimal sfnt with a single character mapped to a one-pixel glyph.
        let png = Frame::filled(1, 1, [255; 4]).encode_png().unwrap();
        let mut data = vec![0u8; 180];
        data[..4].copy_from_slice(b"OTTO");
        data[5] = 4;
        for (at, tag, offset, len) in [
            (12, b"cmap", 140, 40),
            (28, b"head", 76, 54),
            (44, b"maxp", 132, 6),
            (60, b"sbix", 180, 36 + png.len() as u32),
        ] {
            data[at..at + 4].copy_from_slice(tag);
            data[at + 11] = offset;
            data[at + 12..at + 16].copy_from_slice(&len.to_be_bytes());
        }
        data[94..96].copy_from_slice(&1000u16.to_be_bytes()); // units per em
        data[137] = 2; // .notdef and the mapped glyph
        for (slot, value) in data[140..].chunks_exact_mut(4).zip([
            1u32,       // one encoding record
            0x0003000A, // Windows Unicode full repertoire
            12,         // subtable offset
            12 << 16,   // format 12
            28,         // subtable length
            0,          // language
            1,          // one group
            ch as u32,  // first and last codepoint
            ch as u32,
            1, // first glyph ID
        ]) {
            slot.copy_from_slice(&value.to_be_bytes());
        }
        // sbix version 1, one strike at offset 12, 30 ppem at 72 dpi.
        data.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 1, 0, 0, 0, 12, 0, 30, 0, 72]);
        // Strike-relative offsets for empty .notdef, glyph 1 and the end.
        for offset in [16, 16, 24 + png.len() as u32] {
            data.extend_from_slice(&offset.to_be_bytes());
        }
        data.extend_from_slice(b"\0\0\0\0png ");
        data.extend_from_slice(&png);
        fontdb::FaceInfo {
            id: ID::dummy(),
            source: fontdb::Source::Binary(Arc::new(data)),
            index: 0,
            families: vec![(name.into(), fontdb::Language::English_UnitedStates)],
            post_script_name: format!("{name}-{stretch:?}"),
            style: fontdb::Style::Normal,
            weight: fontdb::Weight::NORMAL,
            stretch,
            monospaced: false,
        }
    }

    #[test]
    fn normal_width_wins_over_alphabetically_earlier_condensed() {
        let mut db = Database::new();
        db.push_face_info(mock_face("Test", fontdb::Stretch::Condensed, 'a'));
        let normal = db.push_face_info(mock_face("Test", fontdb::Stretch::Normal, 'a'));
        assert_eq!(Index::new(db).aliases["test"], normal);
    }

    fn mock_fallbacks(ch: char) -> Index {
        let mut db = Database::new();
        let ids: Vec<_> = (0..25)
            .map(|n| db.push_face_info(mock_face(&format!("Test{n}"), fontdb::Stretch::Normal, ch)))
            .collect();
        let mut idx = Index::new(db);
        idx.fallback = ids;
        idx
    }

    #[test]
    fn unsupported_characters_do_not_reload_evicted_fallbacks() {
        let idx = mock_fallbacks('a');
        let mut cache = Cache::default();
        let layout = cache.layout(&idx, request("\u{10FF00}\u{10FF01}\u{10FF02}"));
        assert_eq!(layout.items.len(), 3);
        assert!(layout
            .items
            .iter()
            .all(|(_, _, ink)| matches!(ink, Ink::Bitmap(..))));
        assert_eq!(cache.reads, 25);
        assert_eq!(cache.faces.len(), 24);
        cache.layout(&idx, request("\u{10FF03}"));
        assert_eq!(cache.reads, 25);

        let mut cache = Cache::default();
        cache.layout(&idx, request("\u{10FF00}\u{301}\u{10FF01}\u{301}"));
        assert!(cache.reads <= 25, "fallback face reads: {}", cache.reads);
    }

    #[test]
    fn single_kelvin_sign_does_not_reload_evicted_fallbacks() {
        let idx = mock_fallbacks('K');
        let mut cache = Cache::default();
        cache.layout(&idx, request("\u{212A}"));
        assert_eq!(cache.reads, 25);
        assert!(cache.coverage.values().all(|map| map.contains('K')));
        cache.layout(&idx, request("\u{212A}\u{212A}"));
        assert!(cache.reads <= 25, "fallback face reads: {}", cache.reads);
    }

    #[test]
    fn ignorable_clusters_do_not_emit_ink() {
        let idx = mock_fallbacks('a');
        let mut cache = Cache::default();
        for text in [
            "\u{FEFF}\u{2060}\u{00AD}\u{200E}",
            "\u{034F}\u{FE0F}\u{E0100}",
        ] {
            assert!(cache.layout(&idx, request(text)).items.is_empty());
        }
        assert_eq!(cache.reads, 0);

        let layout = cache.layout(&idx, request("a\u{200B}"));
        assert!(matches!(layout.items.as_slice(), [(_, _, Ink::Glyph(_))]));
    }

    #[test]
    fn visible_format_characters_emit_ink() {
        let idx = mock_fallbacks('a');
        let mut cache = Cache::default();
        for ch in ['\u{06DD}', '\u{070F}', '\u{110BD}'] {
            let layout = cache.layout(&idx, request(&ch.to_string()));
            assert!(matches!(layout.items.as_slice(), [(_, _, Ink::Bitmap(c, _))] if *c == ch));
        }
    }

    #[test]
    fn unmapped_combining_grapheme_joiner_preserves_base_glyph() {
        let idx = mock_fallbacks('a');
        let mut cache = Cache::default();
        cache.layout(&idx, request("a")); // Populate fallback coverage.
        let layout = cache.layout(&idx, request("a\u{034F}"));
        assert!(matches!(layout.items.as_slice(), [(_, _, Ink::Glyph(_))]));
    }

    #[test]
    fn unmapped_ignorables_preserve_base_glyph() {
        let idx = mock_fallbacks('a');
        let mut cache = Cache::default();
        for text in [
            "a\u{FE0F}",
            "a\u{200D}",
            "a\u{E0100}",
            "a\u{034F}",
            "a\u{034F}\u{FE0F}",
            "a\u{034F}\u{200D}",
            "a\u{034F}\u{034F}\u{FE0F}",
        ] {
            let layout = cache.layout(&idx, request(text));
            assert!(
                matches!(layout.items.as_slice(), [(_, _, Ink::Glyph(_))]),
                "{text:?}"
            );
        }
    }

    #[test]
    fn unsupported_combining_marks_do_not_reload_evicted_fallbacks() {
        let idx = mock_fallbacks('a');
        let mut cache = Cache::default();
        cache.layout(&idx, request("a\u{1E000}a\u{1E001}a\u{1E002}"));
        assert!(cache.coverage.values().all(|map| map.contains('a')));
        assert!(cache.reads <= 25, "fallback face reads: {}", cache.reads);
    }

    #[test]
    fn standalone_combining_marks_do_not_reload_evicted_fallbacks() {
        let idx = mock_fallbacks('a');
        let mut cache = Cache::default();
        cache.layout(&idx, request("\u{1E000}\u{1E001}\u{1E002}"));
        assert!(cache.reads <= 25, "fallback face reads: {}", cache.reads);

        // The three adjacent marks are one grapheme. A different grapheme checks
        // whether the populated coverage cache prevents a second scan.
        cache.layout(&idx, request("\u{1E000}"));
        assert!(cache.reads <= 25, "fallback face reads: {}", cache.reads);
    }

    #[test]
    fn cluster_coverage_checks_canonical_forms_and_ignorable_characters() {
        let coverage = |chars: &str| {
            let mut bits = Vec::new();
            for ch in chars.chars() {
                let cp = ch as usize;
                if cp / 64 >= bits.len() {
                    bits.resize(cp / 64 + 1, 0);
                }
                bits[cp / 64] |= 1 << (cp % 64);
            }
            Coverage(bits)
        };
        assert!(coverage("が").may_cover_cluster("か\u{3099}"));
        assert!(coverage("é").may_cover_cluster("e\u{301}"));
        assert!(!coverage("e\u{301}").may_cover_cluster("é"));
        assert!(!coverage("é").may_cover_cluster("e\u{301}\u{1E000}"));
        assert!(coverage("👩💻").may_cover_cluster("👩\u{FE0F}\u{200D}💻"));
        assert!(!coverage("👩").may_cover_cluster("👩\u{FE0F}\u{200D}💻"));
        assert!(coverage("").may_cover_cluster("\t\u{034F}\u{200D}\u{E0100}"));
    }

    #[test]
    fn tab_advances_the_second_glyph() {
        let draw = |text| {
            let mut frame = Frame::new(192, 64);
            let region = LayerRegion {
                x0: 0,
                y0: 0,
                full_w: 192,
                full_h: 64,
            };
            paint(&mut frame, region, text, None, 32., [255; 4]);
            frame
        };
        let plain = draw("配信");
        let tabbed = draw("配\t信");
        assert_ne!(tabbed, plain);
        let right_edge = |frame: &Frame| {
            (0..frame.width)
                .rfind(|&x| (0..frame.height).any(|y| frame.pixel(x, y).unwrap()[3] != 0))
                .unwrap()
        };
        assert_eq!(right_edge(&tabbed), right_edge(&plain) + 64);
    }

    #[test]
    fn empty_index_uses_one_bitmap_per_grapheme_and_bounds_cache() {
        let empty = Index::new(Database::new());
        let mut cache = Cache::default();
        let line = cache.layout(&empty, request("Aか\u{3099}👩‍💻"));
        assert_eq!(line.items.len(), 3);
        assert!(matches!(line.items[0].2, Ink::Bitmap('A', _)));
        for n in 0..50 {
            cache.layout(&empty, request(&n.to_string()));
        }
        assert_eq!(cache.layouts.len(), 32);
    }

    #[test]
    fn family_resolution_and_warm_frames() {
        let idx = index();
        let families = list_system_font_families();
        assert!(families
            .windows(2)
            .all(|v| v[0].to_lowercase() < v[1].to_lowercase()));
        for name in families {
            assert!(idx.aliases.contains_key(&name.to_lowercase()));
        }
        let mut cache = Cache::default();
        let req = || Request {
            family: idx
                .aliases
                .get("dejavu sans")
                .or_else(|| idx.aliases.get("arial"))
                .copied(),
            ..request("AV ひらがな・カタカナ・漢字「配信」￥〜。\nか\u{3099}")
        };
        let layout = cache.layout(idx, req());
        if let Some(id) = req().family {
            assert!(cache.faces.iter().any(|(face, _)| *face == id));
            assert!(matches!(layout.items[0].2, Ink::Glyph(_)));
        }
        if ["yu gothic", "meiryo", "noto sans jp", "noto sans cjk jp"]
            .iter()
            .any(|name| idx.aliases.contains_key(*name))
        {
            assert!(layout.items.len() >= 20);
            assert!(layout
                .items
                .iter()
                .all(|(_, _, ink)| matches!(ink, Ink::Glyph(_))));
            assert!(layout.items.iter().any(|(_, _, ink)| matches!(ink, Ink::Glyph(img) if img.data.iter().any(|a| (1..255).contains(a)))));
        }
        let counters = (cache.reads, cache.rasters);
        for _ in 0..60 {
            assert!(Arc::ptr_eq(&layout, &cache.layout(idx, req())));
        }
        assert_eq!(counters, (cache.reads, cache.rasters));
    }

    #[test]
    fn clip_color_line_breaks_and_hostile_sizes() {
        let region = LayerRegion {
            x0: 0,
            y0: 0,
            full_w: 180,
            full_h: 96,
        };
        let draw = |region, size, text| {
            let mut frame = Frame::new(180, 96);
            paint(
                &mut frame,
                region,
                text,
                Some("absent font"),
                size,
                [200, 60, 10, 128],
            );
            frame
        };
        let text = "日本語\r\nTest";
        let frame = draw(region, f32::NAN, text);
        assert_eq!(frame, draw(region, 32., text));
        for rows in frame.data.chunks(180 * 4 * 48) {
            assert!(rows
                .chunks_exact(4)
                .any(|p| p[0] == 200 && p[3] > 0 && p[3] <= 128));
        }
        let shifted = draw(
            LayerRegion {
                x0: 10,
                y0: 8,
                ..region
            },
            32.,
            text,
        );
        for y in 0..88 {
            for x in 0..170 {
                assert_eq!(shifted.pixel(x, y), frame.pixel(x + 10, y + 8));
            }
        }
        let long = "配".repeat(100_000);
        assert_eq!(
            draw(region, 0., &long),
            draw(region, 1., &long[..MAX_CHARS * 3])
        );
        assert_eq!(draw(region, 1025., "A"), draw(region, 1024., "A"));
        assert_eq!(
            draw(
                LayerRegion {
                    x0: u32::MAX,
                    y0: u32::MAX,
                    ..region
                },
                1024.,
                "A"
            ),
            Frame::new(180, 96)
        );
    }
}

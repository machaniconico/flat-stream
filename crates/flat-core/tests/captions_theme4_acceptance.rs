use flat_core::{PresetKind, Project, SubtitleStyle};
use serde_json::Value;

const FIXTURE: &[u8] = include_bytes!("../../../src/test/fixtures/rust-core.json");

#[test]
fn captions_theme4_default_and_explicit_classic_omit_subtitle_style_in_json() {
    let legacy = Project::from_json(r#"{"name":"Legacy scene"}"#).unwrap();
    assert_eq!(legacy.subtitle_style, SubtitleStyle::Classic);

    let default = Project::default();
    assert_eq!(default.subtitle_style, SubtitleStyle::Classic);
    let mut explicit = Project::from_json(r#"{"subtitle_style":"outline"}"#).unwrap();
    explicit.subtitle_style = SubtitleStyle::Classic;
    for project in [default, explicit] {
        let json: Value = serde_json::from_str(&project.to_json().unwrap()).unwrap();
        assert!(json.get("subtitle_style").is_none(), "{json}");
    }
}

#[test]
fn captions_theme4_non_default_subtitle_styles_round_trip_and_unknown_fails() {
    for (style, wire) in [
        (SubtitleStyle::Outline, "outline"),
        (SubtitleStyle::Youtube, "youtube"),
        (SubtitleStyle::Cinema, "cinema"),
    ] {
        let project = Project {
            subtitle_style: style,
            ..Project::default()
        };
        let json = project.to_json().unwrap();
        let serialized: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(serialized["subtitle_style"], wire);
        assert_eq!(Project::from_json(&json).unwrap(), project);
    }
    for raw in [r#""karaoke""#, r#""Classic""#, "42", "null"] {
        assert!(
            Project::from_json(&format!(r#"{{"subtitle_style":{raw}}}"#)).is_err(),
            "{raw}"
        );
    }
}

#[test]
fn captions_theme4_presets_preserve_exact_rust_core_fixture_bytes() {
    let digest: String = sha256(FIXTURE)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        digest,
        "67d323ecdfc581dded765cf729b3c9df0f3aeb2bab44e66502b2f0bcdb58468c"
    );

    let fixture: Value = serde_json::from_slice(FIXTURE).unwrap();
    for preset in PresetKind::all() {
        let pinned = &fixture["presets"][preset.as_str()];
        let json = Project::from_preset(preset).to_json().unwrap();
        // The fixture stores multiple projects in a compact envelope. Compare the
        // standalone bytes and check the raw fixture value for extra or lost keys.
        let expected: Project = serde_json::from_value(pinned.clone()).unwrap();
        assert_eq!(
            json.as_bytes(),
            expected.to_json().unwrap().as_bytes(),
            "{preset:?}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&json).unwrap(),
            *pinned,
            "{preset:?}"
        );
    }
}

// FIPS 180-4 SHA-256, kept local so this fixture pin needs no manifest change
// or platform-specific checksum executable.
fn sha256(bytes: &[u8]) -> [u8; 32] {
    const ROUND: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut hash: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = bytes.to_vec();
    padded.push(0x80);
    padded.resize((padded.len() + 8).div_ceil(64) * 64 - 8, 0);
    padded.extend_from_slice(&(bytes.len() as u64 * 8).to_be_bytes());
    for block in padded.chunks_exact(64) {
        let mut words = [0_u32; 64];
        for (word, input) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes(input.try_into().unwrap());
        }
        for i in 16..64 {
            let x = words[i - 15];
            let y = words[i - 2];
            let sigma_x = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let sigma_y = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            words[i] = words[i - 16]
                .wrapping_add(sigma_x)
                .wrapping_add(words[i - 7])
                .wrapping_add(sigma_y);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = hash;
        for (constant, word) in ROUND.into_iter().zip(words) {
            let choose = (e & f) ^ (!e & g);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let sum_e = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let sum_a = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let first = h
                .wrapping_add(sum_e)
                .wrapping_add(choose)
                .wrapping_add(constant)
                .wrapping_add(word);
            let second = sum_a.wrapping_add(majority);
            [a, b, c, d, e, f, g, h] = [
                first.wrapping_add(second),
                a,
                b,
                c,
                d.wrapping_add(first),
                e,
                f,
                g,
            ];
        }
        for (state, working) in hash.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *state = state.wrapping_add(working);
        }
    }
    let mut digest = [0; 32];
    for (output, word) in digest.chunks_exact_mut(4).zip(hash) {
        output.copy_from_slice(&word.to_be_bytes());
    }
    digest
}

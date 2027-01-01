#![forbid(unsafe_code)]

use flat_core::game_capture::{
    anti_cheat_catalog, classify_anti_cheat_process, is_game_capture_protected_process,
    AntiCheatMatch, AntiCheatProtection, AntiCheatVendor, VendorApproval,
    ANTI_CHEAT_CATALOG_VERSION,
};
use std::collections::BTreeSet;
use std::mem::discriminant;

use AntiCheatVendor::*;
use VendorApproval::{PendingVendorApproval, WgcOnly};

struct CatalogRow {
    vendor: AntiCheatVendor,
    id: &'static str,
    approval: VendorApproval,
    aliases: &'static [&'static str],
    titles: &'static [&'static str],
}

// SPEC §3.1 and S6 A-2.
const CATALOG: &[CatalogRow] = &[
    CatalogRow {
        vendor: EasyAntiCheat,
        id: "easy_anti_cheat",
        approval: PendingVendorApproval,
        aliases: &["easyanticheat", "easyanticheat_launcher", "helldivers2"],
        titles: &["HELLDIVERS 2（EAC 移行後）"],
    },
    CatalogRow {
        vendor: EasyAntiCheatEos,
        id: "easy_anti_cheat_eos",
        approval: PendingVendorApproval,
        aliases: &[
            "easyanticheat_eos",
            "fortnite",
            "fortniteclient-win64-shipping",
            "fortniteclient-win64-shipping_eac",
            "fortniteclient-win64-shipping_eac_eos",
            "fortnitelauncher",
        ],
        titles: &["Fortnite（EAC/EOS 側。汎用名も保守的にこの行へ）"],
    },
    CatalogRow {
        vendor: BattlEye,
        id: "battleye",
        approval: PendingVendorApproval,
        aliases: &[
            "battleye",
            "belservice",
            "beservice",
            "beservice_x64",
            "fortniteclient-win64-shipping_be",
        ],
        titles: &["Fortnite（BattlEye 側）"],
    },
    CatalogRow {
        vendor: RiotVanguard,
        id: "riot_vanguard",
        approval: WgcOnly,
        aliases: &[
            "riotvanguard",
            "valorant",
            "valorant-win64-shipping",
            "vanguard",
            "vgc",
            "vgk",
        ],
        titles: &["VALORANT"],
    },
    CatalogRow {
        vendor: Ricochet,
        id: "ricochet",
        approval: WgcOnly,
        aliases: &["cod", "ricochet", "warzone"],
        titles: &["Call of Duty: Warzone"],
    },
    CatalogRow {
        vendor: FaceitAc,
        id: "faceit_ac",
        approval: WgcOnly,
        aliases: &["cs2", "faceitac", "faceitservice"],
        titles: &["Counter-Strike 2（FACEIT の保護対象。cs2 単独でも製品は安全側に倒す）"],
    },
    CatalogRow {
        vendor: NProtectGameGuard,
        id: "nprotect_gameguard",
        approval: WgcOnly,
        aliases: &[
            "gameguard",
            "gamemon",
            "gamemon.des",
            "gamemon64",
            "gamemon64.des",
            "gguninst",
            "nprotect",
        ],
        titles: &["HELLDIVERS 2（GameGuard 使用時期）"],
    },
    CatalogRow {
        vendor: Xigncode3,
        id: "xigncode3",
        approval: WgcOnly,
        aliases: &[
            "blackdesert64",
            "xigncode",
            "xigncode3",
            "xmag",
            "xxd-0",
            "xxd-0.xem",
        ],
        titles: &["Black Desert（XIGNCODE3 を採用した配信／地域の例）"],
    },
    CatalogRow {
        vendor: EaJavelin,
        id: "ea_javelin",
        approval: WgcOnly,
        aliases: &["apex", "eaanticheat.gameservice", "r5apex", "r5apex_dx12"],
        titles: &["Apex Legends（EA Javelin 移行後）"],
    },
];

// S6 A-1 verbatim transcription, including all 22 entries.
const LEGACY: &[&str] = &[
    "easyanticheat",
    "easyanticheat_eos",
    "easyanticheat_launcher",
    "beservice",
    "beservice_x64",
    "battleye",
    "belservice",
    "vgc",
    "vgk",
    "vanguard",
    "riotvanguard",
    "valorant",
    "valorant-win64-shipping",
    "fortnite",
    "fortnitelauncher",
    "fortniteclient-win64-shipping",
    "fortniteclient-win64-shipping_eac",
    "fortniteclient-win64-shipping_eac_eos",
    "fortniteclient-win64-shipping_be",
    "apex",
    "r5apex",
    "r5apex_dx12",
];

fn expect_vendor(input: &str, vendor: &AntiCheatVendor) {
    let AntiCheatMatch::Protected(row) = classify_anti_cheat_process(input) else {
        panic!("{input:?} should match {}", vendor.id());
    };
    assert_eq!(
        discriminant(&row.vendor),
        discriminant(vendor),
        "{input:?}: expected {}",
        vendor.id()
    );
}

fn mixed_case(value: &str) -> String {
    value
        .bytes()
        .enumerate()
        .map(|(index, byte)| {
            char::from(if index % 2 == 0 {
                byte.to_ascii_uppercase()
            } else {
                byte
            })
        })
        .collect()
}

#[test]
fn p5a3_catalog_v1_is_ordered_unique_and_typed() {
    let version: u16 = ANTI_CHEAT_CATALOG_VERSION;
    assert_eq!(version, 1);
    let catalog = anti_cheat_catalog();
    assert_eq!(catalog.len(), 9);
    assert!(std::ptr::eq(catalog, anti_cheat_catalog()));
    let mut ids = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    for (actual, expected) in catalog.iter().zip(CATALOG) {
        assert_eq!(discriminant(&actual.vendor), discriminant(&expected.vendor));
        assert_eq!(actual.vendor.id(), expected.id);
        assert!(ids.insert(actual.vendor.id()));
        assert!(matches!(
            actual.protection,
            AntiCheatProtection::KernelBlock
        ));
        assert_eq!(
            discriminant(&actual.approval),
            discriminant(&expected.approval)
        );
        assert!(!matches!(actual.approval, VendorApproval::Approved));
        assert_eq!(actual.aliases, expected.aliases);
        assert_eq!(actual.representative_titles, expected.titles);
        assert!(actual.aliases.windows(2).all(|pair| pair[0] < pair[1]));
        for alias in actual.aliases {
            assert!(alias.is_ascii() && *alias == alias.to_ascii_lowercase());
            assert!(aliases.insert(alias));
            assert!(
                matches!(classify_anti_cheat_process(alias), AntiCheatMatch::Protected(row)
                if std::ptr::eq(row, actual)),
                "{alias}"
            );
        }
    }
    assert_eq!(aliases.len(), 43);
}

#[test]
fn p5a3_catalog_matches_target_paths_and_single_exe_suffix() {
    for row in CATALOG {
        for &alias in row.aliases {
            let mixed = mixed_case(alias);
            for input in [
                alias.into(),
                mixed.clone(),
                format!("{alias}.exe"),
                format!("{mixed}.ExE"),
            ] {
                expect_vendor(&input, &row.vendor);
            }
        }
    }
    for path in [
        r"\\host\share\VgC.ExE",
        r"\\?\C:\games\VgC.ExE",
        r"C:\配信 局/VGC.EXE",
        r"/é/🎮/全角/игра/vgc.exe",
    ] {
        expect_vendor(path, &RiotVanguard);
    }
    for name in [
        "fortnite",
        "fortnitelauncher",
        "fortniteclient-win64-shipping",
        "fortniteclient-win64-shipping_eac",
        "fortniteclient-win64-shipping_eac_eos",
    ] {
        expect_vendor(name, &EasyAntiCheatEos);
    }
    expect_vendor("fortniteclient-win64-shipping_be.exe", &BattlEye);
}

#[test]
fn p5a3_catalog_rejects_invalid_leaves_and_near_matches() {
    for input in [
        "",
        "dir/vgc.exe/",
        "vgc.exe\\",
        ".",
        "..",
        ".exe",
        "vgc.exe.exe",
        "vgc.",
        "vgc..exe",
        "vgc.exe.",
        "-vgc",
        "vgc_",
        r"\\?\",
        "\"vgc.exe\"",
        " vgc.exe",
        "vgc.exe ",
        "vgc.exe:stream",
        "C:vgc.exe",
        "ｖｇｃ.exe",
        "vgс.exe",
        "vgc\u{301}.exe",
        "🎮.exe",
        "foo\0/vgc.exe",
        "foo\n/vgc.exe",
        "vgc\u{feff}.exe",
    ] {
        assert!(
            matches!(classify_anti_cheat_process(input), AntiCheatMatch::Invalid),
            "{input:?}"
        );
    }
    for input in [
        "a",
        "exe",
        "ordinary-game.exe",
        "myvgc.exe",
        "vgc.executable",
        "vgk.sys",
        "vg%63.exe",
    ] {
        if input == "vg%63.exe" {
            assert!(matches!(
                classify_anti_cheat_process(input),
                AntiCheatMatch::Invalid
            ));
        } else {
            assert!(
                matches!(classify_anti_cheat_process(input), AntiCheatMatch::Unlisted),
                "{input:?}"
            );
        }
    }
    for cp in (0..=0x1f)
        .chain(0x7f..=0x9f)
        .chain(0x200b..=0x200f)
        .chain(0x2028..=0x202e)
        .chain(0x2066..=0x2069)
        .chain([0x061c, 0x2060, 0xfeff])
    {
        let ch = char::from_u32(cp).unwrap();
        assert!(
            matches!(
                classify_anti_cheat_process(&format!("p{ch}/vgc.exe")),
                AntiCheatMatch::Invalid
            ),
            "U+{cp:04X}"
        );
    }
    for cp in [
        0x0020, 0x00a0, 0x200a, 0x2010, 0x2027, 0x202f, 0x2065, 0x206a,
    ] {
        let ch = char::from_u32(cp).unwrap();
        expect_vendor(&format!("p{ch}/vgc.exe"), &RiotVanguard);
        assert!(
            matches!(
                classify_anti_cheat_process(&format!("v{ch}gc.exe")),
                AntiCheatMatch::Invalid
            ),
            "U+{cp:04X}"
        );
    }
    let path = format!("{}/vgc.exe", "a".repeat(65_536 - "/vgc.exe".len()));
    expect_vendor(&path, &RiotVanguard);
    assert!(matches!(
        classify_anti_cheat_process(&"a".repeat(65_536)),
        AntiCheatMatch::Unlisted
    ));
}

#[test]
fn p5a3_legacy_predicate_preserves_original_truth_table() {
    for alias in LEGACY {
        for stem in [
            alias.to_string(),
            alias.to_ascii_uppercase(),
            mixed_case(alias),
        ] {
            for prefix in [
                "",
                "dir/",
                r"C:\配信 局/",
                r"\\host\share\",
                r"\\?\C:\games\",
            ] {
                for (suffix, expected) in [
                    ("", true),
                    (".exe", true),
                    (".ExE", true),
                    (".exe.exe", false),
                    (".sys", false),
                    (".exe/", false),
                ] {
                    let input = format!("{prefix}{stem}{suffix}");
                    assert_eq!(
                        is_game_capture_protected_process(&input),
                        expected,
                        "{input:?}"
                    );
                }
            }
        }
        let input = format!("parent\0/{alias}.exe");
        assert!(is_game_capture_protected_process(&input));
        assert!(matches!(
            classify_anti_cheat_process(&input),
            AntiCheatMatch::Invalid
        ));
        if let Some(row) = CATALOG.iter().find(|row| row.aliases.contains(alias)) {
            expect_vendor(alias, &row.vendor);
        } else {
            assert!(matches!(
                classify_anti_cheat_process(alias),
                AntiCheatMatch::Unlisted
            ));
        }
    }
    for input in [" vgc.exe", "vgc.exe.exe", "dir/vgc.exe/"] {
        assert!(!is_game_capture_protected_process(input), "{input}");
    }
    for (name, vendor) in [
        ("cs2", FaceitAc),
        ("faceitac", FaceitAc),
        ("blackdesert64", Xigncode3),
        ("cod", Ricochet),
        ("gamemon.des", NProtectGameGuard),
        ("gamemon64.des", NProtectGameGuard),
        ("xxd-0.xem", Xigncode3),
    ] {
        assert!(!is_game_capture_protected_process(name));
        expect_vendor(name, &vendor);
    }
}

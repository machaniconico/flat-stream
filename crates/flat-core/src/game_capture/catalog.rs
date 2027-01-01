#![forbid(unsafe_code)]

pub const ANTI_CHEAT_CATALOG_VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AntiCheatVendor {
    EasyAntiCheat,
    EasyAntiCheatEos,
    BattlEye,
    RiotVanguard,
    Ricochet,
    FaceitAc,
    NProtectGameGuard,
    Xigncode3,
    EaJavelin,
}
impl AntiCheatVendor {
    pub const fn id(self) -> &'static str {
        match self {
            Self::EasyAntiCheat => "easy_anti_cheat",
            Self::EasyAntiCheatEos => "easy_anti_cheat_eos",
            Self::BattlEye => "battleye",
            Self::RiotVanguard => "riot_vanguard",
            Self::Ricochet => "ricochet",
            Self::FaceitAc => "faceit_ac",
            Self::NProtectGameGuard => "nprotect_gameguard",
            Self::Xigncode3 => "xigncode3",
            Self::EaJavelin => "ea_javelin",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VendorApproval {
    PendingVendorApproval,
    Approved,
    WgcOnly,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AntiCheatProtection {
    KernelBlock,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntiCheatPolicy {
    pub vendor: AntiCheatVendor,
    pub protection: AntiCheatProtection,
    pub approval: VendorApproval,
    pub aliases: &'static [&'static str],
    pub representative_titles: &'static [&'static str],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AntiCheatMatch {
    Invalid,
    Unlisted,
    Protected(&'static AntiCheatPolicy),
}

pub fn anti_cheat_catalog() -> &'static [AntiCheatPolicy] {
    static CATALOG: &[AntiCheatPolicy] = &[
        AntiCheatPolicy {
            vendor: AntiCheatVendor::EasyAntiCheat,
            approval: VendorApproval::PendingVendorApproval,
            protection: AntiCheatProtection::KernelBlock,
            aliases: &["easyanticheat", "easyanticheat_launcher", "helldivers2"],
            representative_titles: &["HELLDIVERS 2（EAC 移行後）"],
        },
        AntiCheatPolicy {
            vendor: AntiCheatVendor::EasyAntiCheatEos,
            approval: VendorApproval::PendingVendorApproval,
            protection: AntiCheatProtection::KernelBlock,
            aliases: &[
                "easyanticheat_eos",
                "fortnite",
                "fortniteclient-win64-shipping",
                "fortniteclient-win64-shipping_eac",
                "fortniteclient-win64-shipping_eac_eos",
                "fortnitelauncher",
            ],
            representative_titles: &["Fortnite（EAC/EOS 側。汎用名も保守的にこの行へ）"],
        },
        AntiCheatPolicy {
            vendor: AntiCheatVendor::BattlEye,
            approval: VendorApproval::PendingVendorApproval,
            protection: AntiCheatProtection::KernelBlock,
            aliases: &[
                "battleye",
                "belservice",
                "beservice",
                "beservice_x64",
                "fortniteclient-win64-shipping_be",
            ],
            representative_titles: &["Fortnite（BattlEye 側）"],
        },
        AntiCheatPolicy {
            vendor: AntiCheatVendor::RiotVanguard,
            approval: VendorApproval::WgcOnly,
            protection: AntiCheatProtection::KernelBlock,
            aliases: &[
                "riotvanguard",
                "valorant",
                "valorant-win64-shipping",
                "vanguard",
                "vgc",
                "vgk",
            ],
            representative_titles: &["VALORANT"],
        },
        AntiCheatPolicy {
            vendor: AntiCheatVendor::Ricochet,
            approval: VendorApproval::WgcOnly,
            protection: AntiCheatProtection::KernelBlock,
            aliases: &["cod", "ricochet", "warzone"],
            representative_titles: &["Call of Duty: Warzone"],
        },
        AntiCheatPolicy {
            vendor: AntiCheatVendor::FaceitAc,
            approval: VendorApproval::WgcOnly,
            protection: AntiCheatProtection::KernelBlock,
            aliases: &["cs2", "faceitac", "faceitservice"],
            representative_titles: &[
                "Counter-Strike 2（FACEIT の保護対象。cs2 単独でも製品は安全側に倒す）",
            ],
        },
        AntiCheatPolicy {
            vendor: AntiCheatVendor::NProtectGameGuard,
            approval: VendorApproval::WgcOnly,
            protection: AntiCheatProtection::KernelBlock,
            aliases: &[
                "gameguard",
                "gamemon",
                "gamemon.des",
                "gamemon64",
                "gamemon64.des",
                "gguninst",
                "nprotect",
            ],
            representative_titles: &["HELLDIVERS 2（GameGuard 使用時期）"],
        },
        AntiCheatPolicy {
            vendor: AntiCheatVendor::Xigncode3,
            approval: VendorApproval::WgcOnly,
            protection: AntiCheatProtection::KernelBlock,
            aliases: &[
                "blackdesert64",
                "xigncode",
                "xigncode3",
                "xmag",
                "xxd-0",
                "xxd-0.xem",
            ],
            representative_titles: &["Black Desert（XIGNCODE3 を採用した配信／地域の例）"],
        },
        AntiCheatPolicy {
            vendor: AntiCheatVendor::EaJavelin,
            approval: VendorApproval::WgcOnly,
            protection: AntiCheatProtection::KernelBlock,
            aliases: &["apex", "eaanticheat.gameservice", "r5apex", "r5apex_dx12"],
            representative_titles: &["Apex Legends（EA Javelin 移行後）"],
        },
    ];
    CATALOG
}

// Classify the leaf only. Never resolve caller-supplied paths on the host.
pub fn classify_anti_cheat_process(path: &str) -> AntiCheatMatch {
    use AntiCheatMatch::*;
    if path.chars().any(|c| {
        c.is_control()
            || matches!(c,
                '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
            )
    }) {
        return Invalid;
    }
    let leaf = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let name = leaf.strip_suffix(".exe").unwrap_or(&leaf);
    if name.ends_with(".exe")
        || !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Invalid;
    }
    anti_cheat_catalog()
        .iter()
        .find(|row| row.aliases.contains(&name))
        .map_or(Unlisted, Protected)
}

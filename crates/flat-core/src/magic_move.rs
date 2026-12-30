use crate::model::{
    color_alpha, ease, CropRect, Easing, Layer, LayerKind, MagicMoveTransition, Slide, Transform,
    MAGIC_UNION_EXTENT_LIMIT, PRIVACY_GROUP,
};
use crate::finite_or;

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn interpolate_transform(from: &Transform, to: &Transform, t: f32, easing: Easing) -> Transform {
    let mut from = *from;
    let mut to = *to;
    from.sanitize();
    to.sanitize();
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    if t <= 0.0 {
        return from;
    }
    if t >= 1.0 {
        return to;
    }
    lerp_transform(&from, &to, ease(easing, t))
}

fn lerp_transform(from: &Transform, to: &Transform, p: f32) -> Transform {
    Transform {
        x: lerp(from.x, to.x, p),
        y: lerp(from.y, to.y, p),
        width: lerp(from.width, to.width, p).max(0.0),
        height: lerp(from.height, to.height, p).max(0.0),
        opacity: lerp(from.opacity, to.opacity, p).clamp(0.0, 1.0),
        corner_radius: lerp(from.corner_radius, to.corner_radius, p).max(0.0),
        rotation: lerp(from.rotation, to.rotation, p),
        // f64 is exact for every i32 (f32 rounds values near i32::MAX); `as i32` saturates
        z_index: (from.z_index as f64 + (to.z_index as f64 - from.z_index as f64) * p as f64)
            .round() as i32,
        visible: from.visible || to.visible,
        locked: to.locked,
        blur_radius: lerp(from.blur_radius, to.blur_radius, p).max(0.0),
        crop: CropRect {
            left: lerp(from.crop.left, to.crop.left, p).clamp(0.0, 1.0),
            top: lerp(from.crop.top, to.crop.top, p).clamp(0.0, 1.0),
            right: lerp(from.crop.right, to.crop.right, p).clamp(0.0, 1.0),
            bottom: lerp(from.crop.bottom, to.crop.bottom, p).clamp(0.0, 1.0),
        },
    }
}

fn with_opacity(mut layer: Layer, factor: f32) -> Layer {
    layer.transform.opacity =
        (finite_or(layer.transform.opacity, 1.0) * factor).clamp(0.0, 1.0);
    if factor <= 0.0 {
        layer.transform.visible = false;
    }
    layer
}

/// Interpolates two slides for Magic Move. Layers with the same `id` get their
/// transforms interpolated; layers present in only one slide fade in/out
/// (except "privacy" group masks, which keep their own opacity for the whole transition).
///
/// `t` is normalized progress in `0.0..=1.0`. NaN falls back to 0.0.
pub fn interpolate_slides(from: &Slide, to: &Slide, t: f32) -> Slide {
    // Spring は遷移途中で 1.0 に達するので、端点の判定には生の進捗を使う。
    let raw = if to.transition.kind == crate::TransitionKind::Cut {
        1.0
    } else {
        finite_or(t, 0.0).clamp(0.0, 1.0)
    };
    if raw <= 0.0 {
        let mut slide = from.clone();
        slide.sanitize();
        return slide;
    }
    if raw >= 1.0 {
        let mut slide = to.clone();
        slide.sanitize();
        return slide;
    }

    let easing = to.transition.easing;
    let eased = ease(easing, raw);
    let mut layers: Vec<Layer> = Vec::with_capacity(to.layers.len() + from.layers.len());

    for target in &to.layers {
        if let Some(source) = from.layers.iter().find(|l| l.id == target.id) {
            let mut layer = target.clone();
            // Switch the stack with the content at the raw midpoint.
            if raw < 0.5 {
                layer.filters.clone_from(&source.filters);
            }
            // 片側でも目隠しなら遷移中は目隠しとして扱う(privacy -> 別グループでも途中で透けない。描画順も保つ)
            let privacy = source.is_privacy_group() || target.is_privacy_group();
            layer.group_id = if privacy {
                Some(PRIVACY_GROUP.to_string())
            } else {
                target.group_id.clone().or_else(|| source.group_id.clone())
            };
            // 同じ ID の目隠しも遷移途中(0 < raw < 1)は薄くしない。1 -> 0 の補間で途中が半透明になると
            // 秘密が透けるので、両端の opacity の大きい方を保つ(raw = 0 / 1 は上で両端そのものを返す)
            // visible と z_index も両端の値から決める。退場中の秘密レイヤーより手前に目隠しを保つ
            let (mut src, mut dst) = (source.transform, target.transform);
            src.sanitize();
            dst.sanitize();
            layer.transform = lerp_transform(&src, &dst, eased);
            // 位置・サイズ・角丸・crop が両端で同じ目隠しだけ 1 枚で出す。異なるなら下で 3 枚に分ける
            let same_shape = src.x == dst.x
                && src.y == dst.y
                && src.width == dst.width
                && src.height == dst.height
                && src.corner_radius == dst.corner_radius
                && src.crop == dst.crop;
            if privacy {
                if same_shape {
                    layer.transform.blur_radius = src.blur_radius.min(dst.blur_radius);
                }
                layer.transform.visible = src.visible || dst.visible;
                layer.transform.z_index = src.z_index.max(dst.z_index);
                layer.transform.opacity = finite_or(source.transform.opacity, 1.0)
                    .max(finite_or(target.transform.opacity, 1.0))
                    .clamp(0.0, 1.0);
                // 遷移途中(0 < raw < 1)は両端の矩形を覆う外接矩形にする(補間で動く間に元の位置の秘密が
                // 露出しない)。crop は 0 にして矩形全体を塗る(TS の scene.ts と同じ)。
                // 形が違う場合、外接矩形は追加の覆い。網羅は下の magic-from- / magic-to- の 2 枚で保証する
                let x = src.x.min(dst.x);
                let y = src.y.min(dst.y);
                let right = (src.x + src.width).max(dst.x + dst.width);
                let bottom = (src.y + src.height).max(dst.y + dst.height);
                layer.transform.x = x;
                layer.transform.y = y;
                layer.transform.width = right - x;
                layer.transform.height = bottom - y;
                layer.transform.crop = CropRect { left: 0.0, top: 0.0, right: 0.0, bottom: 0.0 };
            }
            // 両方 privacy で kind の種類が違う(空 Text -> 不透明 ColorCard など)
            let both_privacy_kind_differs = source.is_privacy_group()
                && target.is_privacy_group()
                && std::mem::discriminant(&source.kind) != std::mem::discriminant(&target.kind);
            layer.kind = if both_privacy_kind_differs {
                // 遮蔽力の強い側の kind(同等なら from 側)。空 Text -> ColorCard でも union が ColorCard で塗る
                if occlusion_rank(&target.kind) > occlusion_rank(&source.kind) {
                    target.kind.clone()
                } else {
                    source.kind.clone()
                }
            } else if source.is_privacy_group() {
                // 目隠し側の kind を遷移中(0 < raw < 1)は維持する。両方 privacy なら from 側。
                // ColorCard(privacy) -> 空 Text で途中に kind が切り替わり目隠しが消えるのを防ぐ
                source.kind.clone()
            } else if target.is_privacy_group() {
                target.kind.clone()
            } else {
                kind_for_progress(&source.kind, &target.kind, raw)
            };
            // 色も同様: #000000 -> #00000000 のように透明側へ変わると kind の切替(t >= 0.5)で
            // 遷移途中に目隠しが透明になり秘密が見える。両端のアルファが高い方(同値なら from)を保つ
            // kind が同じ種類のときだけ(Text と ColorCard で色を取り違えて塗らない)
            if privacy && std::mem::discriminant(&source.kind) == std::mem::discriminant(&target.kind) {
                if let (Some(from_color), Some(to_color)) =
                    (kind_color(&source.kind), kind_color(&target.kind))
                {
                    // 両方ともアルファ 0(transparent -> black のように色名・未知の文字列が 0 判定される場合を含む)
                    // なら、どちらを保っても透けるので明示的に不透明な黒で塗る(TS の scene.ts と同じ)
                    let (from_alpha, to_alpha) = (color_alpha(from_color), color_alpha(to_color));
                    let keep = if from_alpha == 0 && to_alpha == 0 {
                        "#000000"
                    } else if to_alpha > from_alpha {
                        to_color
                    } else {
                        from_color
                    };
                    set_kind_color(&mut layer.kind, keep);
                }
            }
            layer.sanitize();
            if privacy {
                // union の width/height は COORD_LIMIT で切り詰めない(x=-999900 / width=1000000 -> x=200 /
                // width=100 の union 幅 1000200 を 1000000 にすると右端 100..200 が露出する)。
                // x/y と両端は sanitize 済みなので幅は最大 3×COORD_LIMIT(描画側は可視域でクリップする)
                let x = src.x.min(dst.x);
                let y = src.y.min(dst.y);
                let right = (src.x + src.width).max(dst.x + dst.width);
                let bottom = (src.y + src.height).max(dst.y + dst.height);
                layer.transform.width = (right - x).clamp(0.0, MAGIC_UNION_EXTENT_LIMIT);
                layer.transform.height = (bottom - y).clamp(0.0, MAGIC_UNION_EXTENT_LIMIT);
            }
            let sides = if privacy && !same_shape {
                // 形が変わる目隠しは外接矩形(元の ID)に加えて、両端の矩形をそれぞれそのまま塗る
                // (角丸の補間で角が欠けたり、外接矩形のクランプで覆う範囲が消えたりしない)。
                // kind・色・group_id は上で決めた目隠しのもの、z_index は両端の大きい方
                let z_index = src.z_index.max(dst.z_index);
                // 両方 privacy で kind の種類が違うときは、各端の矩形にその端の kind(色・内容)をそのまま使う
                // (空 Text -> 不透明 ColorCard で magic-to- が空 Text になり遷移先の遮蔽が失われない)
                let side = |prefix: &str, transform: Transform, end: &Layer| {
                    let mut side = layer.clone();
                    side.id = format!("{prefix}{}", layer.id);
                    side.transform = Transform { z_index, ..transform };
                    if both_privacy_kind_differs {
                        side.kind = end.kind.clone();
                    }
                    side.sanitize();
                    side
                };
                Some([side("magic-from-", src, source), side("magic-to-", dst, target)])
            } else {
                None
            };
            layers.push(layer);
            layers.extend(sides.into_iter().flatten());
        } else {
            let mut layer = target.clone();
            // 目隠し("privacy" グループ)はフェードインさせない。途中の半透明で秘密が透けるので、
            // 遷移が始まった時点(raw > 0)で本来の opacity をそのまま適用する
            let fade = if target.is_privacy_group() { 1.0 } else { eased };
            layer.transform.opacity =
                (finite_or(layer.transform.opacity, 1.0) * fade).clamp(0.0, 1.0);
            if fade <= 0.0 {
                layer.transform.visible = false;
            }
            layer.sanitize();
            layers.push(layer);
        }
    }

    for source in &from.layers {
        if !to.layers.iter().any(|l| l.id == source.id) {
            // 退場する目隠しも遷移の終わり(raw >= 1)まで本来の opacity で残す(安全側)。
            // 早く薄くなると、同じく消えていく秘密レイヤーが遷移中に透けて見える
            let fade = if source.is_privacy_group() { 1.0 } else { 1.0 - eased };
            let layer = with_opacity(source.clone(), fade);
            layers.push(layer);
        }
    }

    Slide {
        id: to.id.clone(),
        name: to.name.clone(),
        background: to.background.clone(),
        layers,
        transition: to.transition.clone(),
    }
}

/// 目隠しとしての遮蔽力(大きいほど強い)。src/lib/scene.ts の occlusionRank と同じ。
/// 0 = 何も塗らない(SubtitleOverlay、空・空白だけの Text、アルファ 0 の Text / ColorCard)、1 = 文字だけ塗る Text、
/// 2 = 矩形を塗る(アルファ > 0 の ColorCard、映像・画像などその他)
fn occlusion_rank(kind: &LayerKind) -> u8 {
    match kind {
        LayerKind::SubtitleOverlay { .. } => 0,
        LayerKind::ColorCard { color } => {
            if color_alpha(color) > 0 {
                2
            } else {
                0
            }
        }
        LayerKind::Text { text, color, .. } => {
            if text.trim().is_empty() || color_alpha(color) == 0 {
                0
            } else {
                1
            }
        }
        _ => 2,
    }
}

fn kind_color(kind: &LayerKind) -> Option<&str> {
    match kind {
        LayerKind::Text { color, .. } | LayerKind::ColorCard { color } => Some(color),
        _ => None,
    }
}

fn set_kind_color(kind: &mut LayerKind, value: &str) {
    if let LayerKind::Text { color, .. } | LayerKind::ColorCard { color } = kind {
        value.clone_into(color);
    }
}

fn kind_for_progress(from: &LayerKind, to: &LayerKind, t: f32) -> LayerKind {
    if t >= 0.5 {
        to.clone()
    } else {
        from.clone()
    }
}

/// Interpolates two slides at the given elapsed time using `to.transition`.
/// A zero-duration transition resolves immediately to `to`.
pub fn interpolate_at_elapsed(from: &Slide, to: &Slide, elapsed_ms: u64) -> Slide {
    interpolate_slides(from, to, to.transition.raw_progress(elapsed_ms))
}

/// Samples a transition at normalized progress using a custom transition config.
pub fn interpolate_with_transition(
    from: &Slide,
    to: &Slide,
    t: f32,
    transition: MagicMoveTransition,
) -> Slide {
    let mut target = to.clone();
    target.transition = transition;
    let raw = if target.transition.is_instant() { 1.0 } else { t };
    interpolate_slides(from, &target, raw)
}

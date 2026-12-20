use std::mem::{offset_of, size_of};
use wgpu::naga::{
    self,
    valid::{Capabilities, ValidationFlags, Validator},
};

pub struct ShaderSource {
    pub name: &'static str,
    pub file: &'static str,
    pub source: &'static str,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniformField {
    pub name: String,
    pub offset: u32,
    pub size: u32,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniformLayout {
    pub name: String,
    pub size: u32,
    pub fields: Vec<UniformField>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderReport {
    pub name: String,
    pub entry_points: Vec<String>,
    pub uniforms: Vec<UniformLayout>,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{shader}: {message}")]
pub struct ShaderValidationError {
    pub shader: String,
    pub message: String,
}

macro_rules! source {
    ($name:literal) => {
        ShaderSource {
            name: $name,
            file: concat!($name, ".wgsl"),
            source: include_str!(concat!("shaders/", $name, ".wgsl")),
        }
    };
}
pub const SHADER_SOURCES: &[ShaderSource] =
    &[source!("layer"), source!("blur"), source!("present")];

// Keep each host layout and its reflection in one declaration.
macro_rules! uniform {
    ($name:ident { $($field:ident:$ty:ty),+ $(,)? }) => {
        #[repr(C)]
        #[derive(Clone, Copy, Default, bytemuck::Zeroable, bytemuck::Pod)]
        pub(crate) struct $name {
            $(pub $field: $ty),+
        }
        impl $name {
            fn layout() -> UniformLayout {
                UniformLayout {
                    name: stringify!($name).into(),
                    size: size_of::<Self>() as u32,
                    fields: vec![$(UniformField {
                        name: stringify!($field).into(),
                        offset: offset_of!(Self, $field) as u32,
                        size: size_of::<$ty>() as u32,
                    }),+],
                }
            }
        }
    };
}
type Vec4 = [f32; 4];
uniform!(LayerUniforms {
    rect: Vec4,
    region: Vec4,
    crop: Vec4,
    options: Vec4,
    keys: [Vec4; crate::MAX_GPU_FILTERS],
    params: [Vec4; crate::MAX_GPU_FILTERS],
});
uniform!(BlurUniforms {
    axis: Vec4,
    shadow: Vec4
});
uniform!(PresentUniforms { window: Vec4 });

pub fn uniform_layouts() -> Vec<UniformLayout> {
    vec![
        BlurUniforms::layout(),
        LayerUniforms::layout(),
        PresentUniforms::layout(),
    ]
}
pub fn validate_wgsl(name: &str, source: &str) -> Result<ShaderReport, ShaderValidationError> {
    let error = |message| ShaderValidationError {
        shader: name.into(),
        message,
    };
    let module =
        naga::front::wgsl::parse_str(source).map_err(|e| error(e.emit_to_string(source)))?;
    Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .map_err(|e| error(e.emit_to_string(source)))?;
    let mut entry_points: Vec<_> = module.entry_points.iter().map(|e| e.name.clone()).collect();
    entry_points.sort();
    let mut uniforms = Vec::new();
    for (_, var) in module.global_variables.iter() {
        if var.space != naga::AddressSpace::Uniform {
            continue;
        }
        let ty = &module.types[var.ty];
        if let naga::TypeInner::Struct { members, span } = &ty.inner {
            uniforms.push(UniformLayout {
                name: ty.name.clone().unwrap_or_default(),
                size: *span,
                fields: members
                    .iter()
                    .map(|m| UniformField {
                        name: m.name.clone().unwrap_or_default(),
                        offset: m.offset,
                        size: module.types[m.ty].inner.size(module.to_ctx()),
                    })
                    .collect(),
            });
        }
    }
    uniforms.sort_by(|a, b| a.name.cmp(&b.name));
    uniforms.dedup();
    Ok(ShaderReport {
        name: name.into(),
        entry_points,
        uniforms,
    })
}
pub fn validate_shaders() -> Result<Vec<ShaderReport>, ShaderValidationError> {
    let layouts = uniform_layouts();
    SHADER_SOURCES
        .iter()
        .map(|s| {
            let report = validate_wgsl(s.name, s.source)?;
            if report.uniforms.len() != 1 || !layouts.contains(&report.uniforms[0]) {
                return Err(ShaderValidationError {
                    shader: s.name.into(),
                    message: format!("uniform layout mismatch: {:?}", report.uniforms),
                });
            }
            Ok(report)
        })
        .collect()
}

//! Precompile the renderer's fixed programs for the target-independent DXBC
//! format. A build does not require a Direct3D device or an active desktop.
#[path = "src/renderer/compiler.rs"]
mod compiler;

use std::{
    env,
    ffi::CStr,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    thread,
};

struct Shader {
    name: &'static str,
    entry: &'static CStr,
    profile: &'static CStr,
    source: String,
}

fn programs() -> Vec<Shader> {
    let mut list = Vec::new();
    let mut add = |name, entry, profile, source: &str| {
        list.push(Shader {
            name,
            entry,
            profile,
            source: source.to_owned(),
        });
    };
    let mesh = include_str!("src/renderer/mesh.hlsl");
    let line = include_str!("src/renderer/line.hlsl");
    add("project", c"project", c"vs_5_0", mesh);
    add("animate", c"animate", c"vs_5_0", mesh);
    add("quad", c"screenQuad", c"vs_5_0", mesh);
    add("strip", c"lineStrip", c"gs_5_0", &format!("{mesh}\n{line}"));
    for (header, surface, lines) in [
        ("", "surface", "lines"),
        ("#define TWO_STAGES 1\n", "layers", "line_layers"),
        ("#define NVIDIA_UNORM 1\n", "surface_nv", "lines_nv"),
        (
            "#define TWO_STAGES 1\n#define NVIDIA_UNORM 1\n",
            "layers_nv",
            "line_layers_nv",
        ),
    ] {
        let source = format!("{header}{mesh}");
        add(surface, c"surface", c"ps_5_0", &source);
        add(
            lines,
            c"lineSurface",
            c"ps_5_0",
            &format!("{source}\n{line}"),
        );
    }
    let depth = include_str!("src/renderer/depth_reduce.hlsl");
    let horizon = include_str!("src/renderer/horizon.hlsl");
    add("screen", c"screen", c"vs_5_0", horizon);
    add("shade", c"shade", c"ps_5_0", horizon);
    add(
        "shade_ms",
        c"shade",
        c"ps_5_0",
        &format!("#define MULTISAMPLED 1\n{horizon}"),
    );
    add("reduce", c"reduce", c"cs_5_0", depth);
    add(
        "reduce_ms",
        c"reduce",
        c"cs_5_0",
        &format!("#define MULTISAMPLED 1\n{depth}"),
    );
    let cull = format!(
        "#define INSTANCE_WORDS {}\n{}",
        compiler::INSTANCE_WORDS,
        include_str!("src/renderer/occlusion.hlsl")
    );
    add("classify", c"classify", c"cs_5_0", &cull);
    add("compact", c"compact", c"cs_5_0", &cull);
    add(
        "transfer",
        c"transfer",
        c"cs_5_0",
        include_str!("src/renderer/blit.hlsl"),
    );
    list
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/renderer/compiler.rs");
    for name in [
        "mesh",
        "line",
        "depth_reduce",
        "occlusion",
        "horizon",
        "blit",
    ] {
        println!("cargo::rerun-if-changed=src/renderer/{name}.hlsl");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo build directory"));
    let jobs = programs();
    let count = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(
            env::var("NUM_JOBS")
                .ok()
                .and_then(|n| n.parse().ok())
                .unwrap_or(1),
        )
        .clamp(1, 8);
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        let run = || {
            while let Some(job) = jobs.get(next.fetch_add(1, Relaxed)) {
                let code = compiler::compile(&job.source, job.entry, job.profile)
                    .unwrap_or_else(|e| panic!("failed to compile {} ({e})", job.name));
                let data = compiler::bytes(&code);
                assert!(
                    data.starts_with(b"DXBC"),
                    "invalid bytecode for {}",
                    job.name
                );
                fs::write(out.join(format!("{}.cso", job.name)), data)
                    .expect("write compiled shader");
            }
        };
        for _ in 1..count {
            scope.spawn(run);
        }
        run();
    });
}

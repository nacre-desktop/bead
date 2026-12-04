// SPDX-License-Identifier: MIT
//! B0480: the Line to light pass on a real GL device, and its baked noise.
use super::*;
use crate::fade_maps::build;
use glutin::{api::egl, config::ConfigSurfaceTypes};

const SIZE: (u32, u32) = (40, 30);
const SOFT: f32 = 0.4;

/// B0480: the baked noise is the preview's fbm: smooth, spread over 0..1 (GLSL's fract taken
/// as Rust's, which keeps the sign, would pin about half of it at 0).
#[test]
fn the_baked_noise_is_smooth_and_spread_over_the_range() {
    let (noise, w) = (noise_texels(), NOISE.0 as usize);
    assert_eq!(noise.len(), w * NOISE.1 as usize);
    let mean = noise.iter().map(|&v| f64::from(v)).sum::<f64>() / noise.len() as f64;
    assert!((60. ..195.).contains(&mean), "{mean}");
    assert!(noise.iter().filter(|&&v| v == 0).count() < noise.len() / 100);
    let across = noise
        .chunks(w)
        .flat_map(|row| row.windows(2).map(|p| p[0].abs_diff(p[1])));
    let down = noise.iter().zip(&noise[w..]).map(|(a, b)| a.abs_diff(*b));
    assert!(across.chain(down).all(|step| step <= 14));
}

unsafe extern "system" fn no_swap(
    _: *const std::ffi::c_void,
    _: *const std::ffi::c_void,
    _: *const i32,
    _: i32,
) -> u32 {
    0
}
/// A surfaceless context on an EGL device (Mesa's software one in the container), current
/// on this thread, as a transport.
fn transport(api: ContextApi) -> Transport {
    let devices: Vec<_> = egl::device::Device::query_devices()
        .expect("EGL device enumeration")
        .collect();
    let software = devices
        .iter()
        .find(|d| d.extensions().contains("EGL_MESA_device_software"));
    let device = software.or(devices.first()).expect("an EGL device");
    // SAFETY: no native display is involved.
    let display = unsafe { egl::display::Display::with_device(device, None) };
    let display = Display::Egl(display.expect("EGL display"));
    let template = ConfigTemplateBuilder::new()
        .with_alpha_size(8)
        .with_surface_type(ConfigSurfaceTypes::empty())
        .build();
    // SAFETY: no native window is involved.
    let config = unsafe { display.find_configs(template) }.unwrap().next();
    let config = config.expect("an EGL config");
    let attrs = ContextAttributesBuilder::new()
        .with_context_api(api)
        .build(None);
    // SAFETY: the config belongs to this display.
    #[allow(unreachable_patterns)]
    let context = match unsafe { display.create_context(&config, &attrs) }.unwrap() {
        NotCurrentContext::Egl(context) => context.make_current_surfaceless().unwrap(),
        _ => unreachable!("EGL only"),
    };
    Transport {
        display,
        config,
        context: Some(PossiblyCurrentContext::Egl(context)),
        upload: None,
        swap_damage: no_swap,
        surfaceless: true,
        generation: next_generation(),
        warm: Vec::new().into(),
    }
}
fn desktop() -> ContextApi {
    ContextApi::OpenGl(Some(Version::new(3, 3)))
}
fn functions(transport: &Transport) -> glow::Context {
    // SAFETY: the transport's context is current on this thread.
    unsafe {
        glow::Context::from_loader_function_cstr(|name| {
            transport.display.get_proc_address(name).cast()
        })
    }
}
/// A picture whose rows all differ, so a flip shows.
fn picture(seed: u8) -> Vec<u8> {
    let (w, h) = SIZE;
    (0..w * h)
        .flat_map(|n| {
            let (x, y) = ((n % w) as u8, (n / w) as u8);
            [(x * 6) ^ seed, y * 8, seed.wrapping_add(y * 5), 255]
        })
        .collect()
}
/// A SIZE RGBA8 texture in a framebuffer bound for drawing.
unsafe fn target(gl: &glow::Context) -> glow::Texture {
    // SAFETY: the caller's context is current.
    unsafe {
        let texture = gl.create_texture().unwrap();
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        let (w, h) = (SIZE.0 as i32, SIZE.1 as i32);
        let (rgba, bytes) = (glow::RGBA, glow::UNSIGNED_BYTE);
        let none = glow::PixelUnpackData::Slice(None);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            w,
            h,
            0,
            rgba,
            bytes,
            none,
        );
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, gl.create_framebuffer().ok());
        let at = glow::COLOR_ATTACHMENT0;
        gl.framebuffer_texture_2d(
            glow::DRAW_FRAMEBUFFER,
            at,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        texture
    }
}
/// A texture's pixels, top row first (GL reads rows bottom-up); the read binding is kept.
unsafe fn read(gl: &glow::Context, texture: glow::Texture, (w, h): (u32, u32)) -> Vec<u8> {
    let mut pixels = vec![0; (w * h * 4) as usize];
    // SAFETY: the caller's context is current; `pixels` holds w*h RGBA8.
    unsafe {
        let kept = gl.get_parameter_i32(glow::READ_FRAMEBUFFER_BINDING);
        let fbo = gl.create_framebuffer().unwrap();
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fbo));
        let at = glow::COLOR_ATTACHMENT0;
        gl.framebuffer_texture_2d(
            glow::READ_FRAMEBUFFER,
            at,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        let out = glow::PixelPackData::Slice(Some(&mut pixels));
        let (format, kind) = (glow::RGBA, glow::UNSIGNED_BYTE);
        gl.read_pixels(0, 0, w as i32, h as i32, format, kind, out);
        let kept = NonZeroU32::new(kept as u32).map(glow::NativeFramebuffer);
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, kept);
        gl.delete_framebuffer(fbo);
    }
    pixels
        .chunks(w as usize * 4)
        .rev()
        .flatten()
        .copied()
        .collect()
}
fn near(a: &[u8], b: &[u8], what: &str) {
    let worst = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max();
    assert!(
        a.len() == b.len() && worst <= Some(1),
        "{what}: worst step {worst:?}"
    );
}
fn fader(transport: &Transport, from: &[u8], to: &[u8]) -> WallpaperFader {
    let mut fader = WallpaperFader::new(transport, SIZE, from, to).unwrap();
    fader
        .set_maps(&build(to, SIZE.0, SIZE.1, [[0; 3]; 3]).unwrap())
        .unwrap();
    fader
}

/// B0480 (a): the pass builds on both GLSL flavours with no error in its log.
#[test]
#[ignore = "needs a GL device (Mesa llvmpipe): run by the B0480 night checks"]
fn the_program_compiles_and_links_for_desktop_gl_and_gles() {
    for api in [desktop(), ContextApi::Gles(Some(Version::new(3, 0)))] {
        let transport = transport(api);
        let gl = functions(&transport);
        assert_eq!(gl.version().is_embedded, matches!(api, ContextApi::Gles(_)));
        // SAFETY: the context is current.
        let log = unsafe {
            let (program, ..) = compile(&gl).unwrap_or_else(|e| panic!("{api:?}: {e}"));
            gl.get_program_info_log(program)
        };
        println!("LINE_TO_LIGHT_PROGRAM api={api:?} log={log:?}");
        assert!(!log.to_lowercase().contains("error"), "{log}");
    }
}

/// B0480 (b): after a warm prime's `prepare_line` no draw compiles; t = 0 shows `from`, t = 1
/// shows `to`; a retarget bakes the running pose into a FLIP_Y `from`, and the next frame
/// continues it upright (centre, top and bottom rows).
#[test]
#[ignore = "needs a GL device (Mesa llvmpipe): run by the B0480 night checks"]
fn the_pass_runs_from_old_to_new_and_a_retarget_continues_upright() {
    let transport = transport(desktop());
    let gl = functions(&transport);
    let (from, to) = (picture(0), picture(90));
    let mut fader = WallpaperFader::new(&transport, SIZE, &from, &to).unwrap();
    assert!(fader.line.program.is_none());
    fader.prepare_line().unwrap();
    let program = fader.line.program.as_ref().map(|(program, ..)| *program);
    assert!(
        program.is_some() && fader.line.textures.len() == 1,
        "program and noise"
    );
    let maps = build(&to, SIZE.0, SIZE.1, [[0; 3]; 3]).unwrap();
    fader.set_maps(&maps).unwrap();
    // SAFETY: the context is current.
    let texture = unsafe { target(&gl) };
    let fbo = unsafe { gl.get_parameter_i32(glow::DRAW_FRAMEBUFFER_BINDING) };
    let fbo = NonZeroU32::new(fbo as u32).map(glow::NativeFramebuffer);
    let frame = |fader: &mut WallpaperFader, blend| {
        fader.last = (blend, WallpaperBlend::LineToLight { soft: SOFT });
        // SAFETY: as above; the test's framebuffer, which a retarget unbinds.
        unsafe { gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, fbo) };
        fader.line(false, blend, SOFT).unwrap();
        // SAFETY: as above.
        unsafe { read(&gl, texture, SIZE) }
    };
    near(&frame(&mut fader, 0.), &from, "t = 0");
    let drawn_with = fader.line.program.as_ref().map(|(program, ..)| *program);
    assert_eq!(drawn_with, program, "the draw compiled nothing");
    near(&frame(&mut fader, 1.), &to, "t = 1");
    let before = frame(&mut fader, 0.7);
    fader.retarget(Pixels::Rgba(&picture(200))).unwrap();
    let baked = fader
        .canvas
        .image_info(fader.from.as_ref().unwrap().id)
        .unwrap();
    assert!(baked.flags().contains(femtovg::ImageFlags::FLIP_Y));
    let after = frame(&mut fader, 0.);
    let row = SIZE.0 as usize * 4;
    let (top, bottom) = (0..row, before.len() - row..before.len());
    let centre = (SIZE.1 as usize / 2) * row + SIZE.0 as usize * 2;
    for (part, what) in [(top.clone(), "top"), (bottom.clone(), "bottom")]
        .into_iter()
        .chain([(centre..centre + 4, "centre")])
    {
        near(&after[part.clone()], &before[part], what);
    }
    let flip = before[top]
        .iter()
        .zip(&before[bottom])
        .any(|(a, b)| a.abs_diff(*b) > 40);
    assert!(flip, "the top and bottom rows differ, so a flip would show");
}

/// B0480 (c): the pass and the map upload put back every state they save, on success and
/// on a failed draw (the window of a surfaceless context).
#[test]
#[ignore = "needs a GL device (Mesa llvmpipe): run by the B0480 night checks"]
fn the_pass_and_the_map_upload_leave_the_saved_gl_state_as_they_found_it() {
    let transport = transport(desktop());
    let gl = functions(&transport);
    let mut fader = fader(&transport, &picture(0), &picture(90));
    let maps = build(&picture(90), SIZE.0, SIZE.1, [[0; 3]; 3]).unwrap();
    // SAFETY: the context is current; every name is made here.
    unsafe {
        // Unusual values for every saved state, so a reset to defaults would show.
        target(&gl);
        gl.use_program(Some(compile(&gl).unwrap().0));
        gl.bind_vertex_array(gl.create_vertex_array().ok());
        for unit in 0..5 {
            gl.active_texture(glow::TEXTURE0 + unit);
            gl.bind_texture(glow::TEXTURE_2D, gl.create_texture().ok());
        }
        gl.active_texture(glow::TEXTURE3);
        for cap in [glow::BLEND, glow::SCISSOR_TEST, glow::STENCIL_TEST] {
            gl.enable(cap);
        }
        gl.viewport(3, 4, 17, 9);
        let before = Saved::take(&gl);
        fader.set_maps(&maps).unwrap();
        assert_eq!(Saved::take(&gl), before, "set_maps");
        fader.line(false, 0.5, SOFT).unwrap();
        assert_eq!(Saved::take(&gl), before, "a draw");
        println!("window draw: {:?}", fader.line(true, 0.5, SOFT).err());
        assert_eq!(Saved::take(&gl), before, "a draw to the window");
        assert_eq!(gl.get_error(), 0);
    }
}

/// B0480 (d): femtovg's next frame after the pass is the frame it draws alone, though its
/// target stays cached (no rebind): the pass drew into it, then failed on the window.
#[test]
#[ignore = "needs a GL device (Mesa llvmpipe): run by the B0480 night checks"]
fn femtovgs_next_frame_after_the_pass_is_unchanged() {
    let transport = transport(desktop());
    let gl = functions(&transport);
    let mut fader = fader(&transport, &picture(0), &picture(90));
    // Not the fader's size: a viewport left behind would show.
    let (w, h) = (32, 24);
    let flags = femtovg::ImageFlags::FLIP_Y | femtovg::ImageFlags::PREMULTIPLIED;
    let rgba = femtovg::PixelFormat::Rgba8;
    let image = fader.canvas.create_image_empty(w, h, rgba, flags).unwrap();
    let texture = fader.canvas.get_native_texture(image).unwrap();
    let source = fader.from.as_ref().unwrap().id;
    // Once: set_size queues a Screen target, which would rebind on every frame.
    fader.canvas.set_size(w as u32, h as u32, 1.);
    let scene = |canvas: &mut femtovg::Canvas<femtovg::renderer::OpenGl>| {
        canvas.set_render_target(femtovg::RenderTarget::Image(image));
        canvas.clear_rect(0, 0, w as u32, h as u32, femtovg::Color::rgb(20, 40, 60));
        let mut shape = femtovg::Path::new();
        shape.rounded_rect(2., 2., 20., 14., 4.);
        canvas.fill_path(
            &shape,
            &femtovg::Paint::color(femtovg::Color::rgb(250, 0, 0)),
        );
        let mut concave = femtovg::Path::new();
        concave.move_to(0., 0.);
        for (x, y) in [(30., 0.), (15., 12.), (30., 24.), (0., 24.)] {
            concave.line_to(x, y);
        }
        canvas.fill_path(
            &concave,
            &femtovg::Paint::image(source, 0., 0., 32., 24., 0., 0.5),
        );
        canvas.flush();
    };
    // SAFETY: the context is current.
    let frame = || unsafe { read(&gl, texture, (w as u32, h as u32)) };
    let differ = |a: &[u8], b: &[u8]| a.iter().zip(b).filter(|(a, b)| a != b).count();
    // The first frame binds the target; the next ones find it cached, as after a pass.
    scene(&mut fader.canvas);
    let first = frame();
    scene(&mut fader.canvas);
    let alone = frame();
    println!("FEMTOVG_REPEAT differ={}", differ(&first, &alone));
    fader.line(false, 0.5, SOFT).unwrap();
    assert_ne!(frame(), alone, "the pass drew into femtovg's bound target");
    let _ = fader.line(true, 0.5, SOFT);
    scene(&mut fader.canvas);
    let changed = differ(&frame(), &alone);
    assert_eq!(changed, 0, "bytes of femtovg's next frame that changed");
    fader.canvas.delete_image(image);
}

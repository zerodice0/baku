//! Failed and cancelled scripts restore both the live (possibly dirty) image buffers and packed
//! bytes. These can differ for an image painted after packing, and a generated image can have
//! live pixels without any packed bytes at all.

use ba_commands::{HandlerRegistry, SessionState};
use ba_protocol::{BaConfig, CommandError};
use ba_spec::SpecRegistry;
use crate::support::{NativeEngine, shared_engine};
use serde_json::{Value, json};

struct Session<'a> {
    eng: &'a mut NativeEngine,
    handlers: HandlerRegistry,
    specs: SpecRegistry,
    state: SessionState,
    cfg: BaConfig,
}

impl<'a> Session<'a> {
    fn new(eng: &'a mut NativeEngine, name: &str) -> Self {
        let mut session = Self {
            eng,
            handlers: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state: SessionState::new(name),
            cfg: BaConfig::default(),
        };
        session.call("session.reset", json!({})).expect("reset");
        session
    }

    fn call(&mut self, cmd: &str, params: Value) -> Result<Value, CommandError> {
        self.handlers.dispatch(
            cmd,
            &params,
            self.eng,
            &mut self.state,
            &mut self.cfg,
            &self.specs,
        )
    }

    /// The run's whole return value: inline, or in result_file past the inline limit.
    fn run(&mut self, code: &str) -> Value {
        let params = json!({"code": code});
        let out = self
            .call("script.run", params)
            .unwrap_or_else(|e| panic!("{code} failed: {e:?}"));
        match out.get("result_file").and_then(Value::as_str) {
            Some(path) => serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap(),
            None => out["result"].clone(),
        }
    }

    fn fails(&mut self, code: &str) -> CommandError {
        self.call("script.run", json!({"code": code}))
            .expect_err("the run fails")
    }

    /// Every pixel, dirty flag, packed size and source of the named images, with the frame and
    /// the object count.
    fn images(&mut self, names: &[&str]) -> Value {
        self.run(&format!(
            "const state = {{frame: C.scene.frame_current, objects: C.scene.objects.length}};\n\
             for (const name of {}) {{\n\
               const image = D.images[name];\n\
               state[name] = {{pixels: Array.from(image.pixels), dirty: image.is_dirty, \
                 packed: image.packed_file ? image.packed_file.size : null, source: image.source}};\n\
             }}\n\
             return state;",
            json!(names)
        ))
    }
}

/// A byte image G and a float image F, generated and then painted: values no generator gives.
const PAINTED: &str = "const g = D.images.new('G', 4, 4);\n\
    g.pixels.foreach_set(new Float32Array(64).map((_, i) => ((i * 37) % 256) / 255));\n\
    const f = D.images.new('F', 4, 4, {float_buffer: true});\n\
    f.pixels.foreach_set(new Float32Array(64).map((_, i) => i / 64 + 0.001));\n\
    return null;";

/// Changes other than pixels, then a failure.
const OTHER_THEN_FAIL: &str = "C.scene.frame_current = 7;\n\
    C.scene.collection.objects.link(D.objects.new('x', null));\n\
    throw new Error('spike');";

#[test]
fn a_rolled_back_run_keeps_unsaved_painted_pixels() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-px-other");
        s.run(PAINTED);
        let before = s.images(&["G", "F"]);
        assert_eq!(before["G"]["dirty"], true, "{before}");
        assert_eq!(before["F"]["dirty"], true, "{before}");
        assert_eq!(before["G"]["source"], "GENERATED", "{before}");

        let error = s.fails(OTHER_THEN_FAIL);
        let details = error.details.clone().unwrap_or_default();
        assert_eq!(details["rolled_back"], true, "{error:?}");
        assert!(details.get("pixels_not_restored").is_none(), "{error:?}");
        assert_eq!(s.images(&["G", "F"]), before);
    });
}

#[test]
fn a_rolled_back_run_that_painted_keeps_the_pixels_from_before_it() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-px-painted");
        s.run(PAINTED);
        let before = s.images(&["G", "F"]);

        let error = s.fails(
            "D.images['G'].pixels.foreach_set(new Float32Array(64).fill(0.9));\n\
             D.images['F'].pixels.foreach_set(new Float32Array(64).fill(0.9));\n\
             C.scene.frame_current = 7;\n\
             throw new Error('spike');",
        );
        assert_eq!(
            error.details.clone().unwrap_or_default()["rolled_back"],
            true,
            "{error:?}"
        );
        assert_eq!(s.images(&["G", "F"]), before);
    });
}

#[test]
fn a_rolled_back_run_leaves_a_packed_image_as_it_was() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-px-packed");
        s.run(
            "const p = D.images.new('P', 4, 4, {alpha: true});\n\
             p.pixels.foreach_set(new Float32Array(64).map((_, i) => ((i * 53) % 256) / 255));\n\
             p.pack();\n\
             return null;",
        );
        let before = s.images(&["P"]);
        assert_eq!(before["P"]["dirty"], false, "{before}");
        assert!(
            before["P"]["packed"].as_u64().is_some_and(|n| n > 0),
            "{before}"
        );

        let error = s.fails(
            "D.images['P'].pixels.foreach_set(new Float32Array(64).fill(0.9));\n\
             C.scene.frame_current = 7;\n\
             throw new Error('spike');",
        );
        assert_eq!(
            error.details.clone().unwrap_or_default()["rolled_back"],
            true,
            "{error:?}"
        );
        assert_eq!(s.images(&["P"]), before);
    });
}

#[test]
fn a_rolled_back_run_keeps_the_pixels_a_packed_image_was_painted_after_packing() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-px-packed-painted");
        s.run(
            "const p = D.images.new('P', 4, 4, {alpha: true});\n\
             p.pixels.foreach_set(new Float32Array(64).map((_, i) => ((i * 53) % 256) / 255));\n\
             p.pack();\n\
             p.pixels.foreach_set(new Float32Array(64).map((_, i) => ((i * 29) % 256) / 255));\n\
             return null;",
        );
        let before = s.images(&["P"]);
        assert_eq!(before["P"]["dirty"], true, "{before}");
        assert!(
            before["P"]["packed"].as_u64().is_some_and(|n| n > 0),
            "{before}"
        );

        let error = s.fails(
            "D.images['P'].pixels.foreach_set(new Float32Array(64).fill(0.9));\n\
             C.scene.frame_current = 7;\n\
             throw new Error('spike');",
        );
        let details = error.details.clone().unwrap_or_default();
        assert_eq!(details["rolled_back"], true, "{error:?}");
        assert!(details.get("pixels_not_restored").is_none(), "{error:?}");
        assert_eq!(s.images(&["P"]), before);
    });
}

#[test]
fn cancellation_rolls_back_pixels_packed_bytes_and_outputs_together() {
    use ba_commands::handlers::jobs::with_request_cancel;
    use ba_core::dom::Kind;
    use std::{fs, sync::Arc, sync::atomic::{AtomicBool, Ordering}, time::{Duration, Instant}};

    shared_engine(|eng| {
        let mut s = Session::new(eng, "test-cancel-painted-files");
        s.run(PAINTED);
        s.run("const p = D.images.new('P', 4, 4, {alpha:true});
               p.pixels.foreach_set(new Float32Array(64).fill(0.25));
               p.pack();
               p.pixels.foreach_set(new Float32Array(64).fill(0.5));");
        let before = s.images(&["G", "F", "P"]);
        let packed = |eng: &NativeEngine| {
            eng.image_packed_bytes(eng.find(Kind::Image, "P").unwrap()).unwrap().unwrap()
        };
        let before_packed = packed(s.eng);
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let output = dir.path().join("paint.png");
        s.call("image.save", json!({"image":"P", "path":output})).unwrap();
        let before_output = fs::read(&output).unwrap();
        let gone = Arc::new(AtomicBool::new(false));
        let request = Arc::clone(&gone);
        let observed = ready.clone();
        let writer = output.clone();
        let canceller = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !observed.exists() {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let written = fs::read(writer).unwrap();
            gone.store(true, Ordering::SeqCst);
            Some(written)
        });
        let result = with_request_cancel(request, || {
            s.call("script.run", json!({"root":dir.path(), "timeout_ms":5000,
                "code":r#"
                    const p = D.images['P'];
                    p.pixels.foreach_set(new Float32Array(64).fill(0.75));
                    p.pack();
                    D.images['F'].pixels.foreach_set(new Float32Array(64).fill(0.9));
                    C.scene.frame_current = 4;
                    await ba.image.save({image:'P', path:'paint.png'});
                    fs.write('ready', 'edited');
                    while (true) {}
                "#}))
        });
        assert_ne!(canceller.join().unwrap().expect("script published its marker"), before_output);
        let error = result.unwrap_err();
        assert_eq!(error.code, ba_protocol::ErrorCode::JobCancelled, "{error:?}");
        assert_eq!(error.details.unwrap()["rolled_back"], true);
        assert_eq!(s.images(&["G", "F", "P"]), before);
        assert_eq!(packed(s.eng), before_packed);
        assert_eq!(fs::read(output).unwrap(), before_output);
        assert!(!ready.exists());
    });
}

#[test]
fn a_rolled_back_run_without_painted_images_keeps_a_clean_generated_one() {
    shared_engine(|eng| {
        let mut s = Session::new(eng, "teartest-px-clean");
        s.run("D.images.new('C', 4, 4); return null;");
        let before = s.images(&["C"]);
        assert_eq!(before["C"]["dirty"], false, "{before}");

        s.fails(OTHER_THEN_FAIL);
        assert_eq!(s.images(&["C"]), before);
    });
}

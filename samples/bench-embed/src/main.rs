use j8::{
    builtins::Builtins,
    compiler::{Compile, DebugInfo},
    executor::Executor,
    frame::{CreateParams, Isolate, Source},
    platform::DefaultPlatform,
};
use std::{fmt::Write as _, hint::black_box, sync::Arc, time::Instant};

const CASES: [(&str, &str); 12] = [
    ("fib", include_str!("../../benchv8/bench/fib.js")),
    ("loop", include_str!("../../benchv8/bench/loop.js")),
    ("objects", include_str!("../../benchv8/bench/objects.js")),
    ("array", include_str!("../../benchv8/bench/array.js")),
    ("sort", include_str!("../../benchv8/bench/sort.js")),
    ("string", include_str!("../../benchv8/bench/string.js")),
    ("closures", include_str!("../../benchv8/bench/closures.js")),
    ("classes", include_str!("../../benchv8/bench/classes.js")),
    (
        "collections",
        include_str!("../../benchv8/bench/collections.js"),
    ),
    ("json-text", include_str!("json-text.js")),
    ("json", include_str!("../../benchv8/bench/json.js")),
    ("regexp", include_str!("../../benchv8/bench/regexp.js")),
];

fn compile_bundle(text: &str) -> j8::bytecode::Module {
    <j8::bytecode::Module as Compile>::compile_direct(
        &Source {
            text: black_box(text),
            file: "bundle.js",
        },
        false,
        false,
        DebugInfo::default(),
    )
    .unwrap()
}

fn compiler_or_loader(case: &str, warmups: usize, samples: usize) {
    let mut bundle = String::new();
    for i in 0..900 {
        writeln!(
            bundle,
            "function handler{i}(o) {{ const tag = 'component-{i}'; return x => tag + (o.value + x + {i}); }}"
        ).unwrap();
    }
    let bundle: Arc<str> = bundle.into();
    let compiled = (case == "load").then(|| compile_bundle(&bundle));
    for r in 0..warmups + samples {
        let (elapsed, result, heap) = if let Some(compiled) = &compiled {
            let platform = DefaultPlatform::default();
            let exec = Executor::default();
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let unit = compiled.clone();
            let text = bundle.clone();
            let at = Instant::now();
            isolate.scope(|mc| black_box(exec.load(mc, unit, text)));
            (
                at.elapsed().as_nanos(),
                exec.live_functions(),
                isolate.heap_used(),
            )
        } else {
            let at = Instant::now();
            let unit = compile_bundle(&bundle);
            (at.elapsed().as_nanos(), unit.functions.len(), 0)
        };
        if r >= warmups {
            println!("{elapsed}\t{result}\t{heap}");
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let case = args.next().expect("pass a benchmark name");
    let samples: usize = args.next().map_or(5, |s| s.parse().unwrap());
    let warmups: usize = args.next().map_or(2, |s| s.parse().unwrap());
    assert_ne!(samples, 0);
    if matches!(case.as_str(), "compile" | "load") {
        compiler_or_loader(&case, warmups, samples);
        return;
    }
    if case == "cold" {
        for r in 0..warmups + samples {
            let at = Instant::now();
            let platform = DefaultPlatform::default();
            let exec = Executor::default();
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let cx = isolate.create_context(&Builtins);
            let value = exec
                .eval(
                    &mut isolate,
                    &cx,
                    &Source {
                        text: "1 + 2",
                        file: "boot.js",
                    },
                )
                .unwrap();
            let elapsed = at.elapsed().as_nanos();
            let result = isolate.enter(&cx, &exec, |s| {
                s.to_string(s.local(&value)).unwrap().to_string()
            });
            if r >= warmups {
                println!("{elapsed}\t{result}\t{}", isolate.heap_used());
            }
        }
        return;
    }
    let (name, gc) = case
        .strip_suffix("-gc")
        .map_or((case.as_str(), false), |name| (name, true));
    let js = CASES.iter().find(|(c, _)| *c == name).unwrap().1.trim_end();
    let (body, result) = js.rsplit_once('\n').unwrap();
    let body = format!(
        "(() => {{\n{body}\nreturn {};\n}})",
        result.trim_end_matches(';')
    );
    let platform = DefaultPlatform::default();
    let exec = Executor::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let cx = isolate.create_context(&Builtins);
    let callable = exec
        .eval(
            &mut isolate,
            &cx,
            &Source {
                text: &body,
                file: "bench.js",
            },
        )
        .unwrap();
    for r in 0..warmups + samples {
        let (at, result) = isolate.enter(&cx, &exec, |s| {
            let callee = s.local(&callable);
            let at = Instant::now();
            let outcome = s.call(callee, j8::frame::Value::Undefined, &[]).unwrap();
            (
                at.elapsed().as_nanos(),
                s.to_string(outcome).unwrap().to_string(),
            )
        });
        if gc {
            let before = Instant::now();
            isolate.collect();
            let collect = before.elapsed().as_nanos();
            if r >= warmups {
                println!("{at}\t{result}\t{}\t{collect}", isolate.heap_used());
            }
        } else if r >= warmups {
            println!("{at}\t{result}\t{}", isolate.heap_used());
        }
    }
}

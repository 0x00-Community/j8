//! Arrays with holes: a change of length keeps the elements it should, drops the others, and costs what it changes, not what the array holds.

use std::num::NonZeroUsize;
use std::time::Duration;

use j8executor::Executor;
use j8platform::DefaultPlatform;

j8::runtime! {
    Holes{}
}

/// The ways an array comes to have a hole at 0.
const MADE: [&str; 4] = ["new Array(1)", "[,]", "(() => { const a = [1]; delete a[0]; return a; })()", "(() => { const a = []; a.length = 1; return a; })()"];

const CASES: [(&str, &str); 6] = [
    ("for (let i = 1; i < 9; i++) a.push(i); JSON.stringify(a) + a.length + (0 in a)", "[null,1,2,3,4,5,6,7,8]9false"),
    ("a.push(1, 2, 3); a.length = 9; JSON.stringify(a) + (4 in a) + a.length", "[null,1,2,3,null,null,null,null,null]false9"),
    ("a.push(1, 2, 3, 4); a.x = 5; a.length = 2; a.length = 5; [a[1], a[2], 2 in a, 4 in a, a.x, a.length].join()", "1,,false,false,5,5"),
    ("a.push(1, 2, 3); [a.pop(), a.pop(), a.length, 2 in a, a[1], a.pop(), a.pop(), a.length].join()", "3,2,2,false,1,1,,0"),
    (
        "a.push(1, 2, 3, 4, 5); Object.defineProperty(a, 3, { configurable: false }); let threw = false; try { (() => { 'use strict'; a.length = 1; })(); } catch (e) { threw = e instanceof TypeError; } [threw, a.length, 3 in a, 4 in a, a[2]].join()",
        "true,4,true,false,2",
    ),
    ("a.push(1); Object.freeze(a); let threw = false; try { a.push(2); } catch (e) { threw = e instanceof TypeError; } [threw, a.length, a[1]].join()", "true,2,1"),
];

#[test]
fn length_changes_keep_and_drop_the_right_elements() {
    let platform = Holes::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = Holes::runtime(set, Executor::default()).expect("runtime");
        for made in MADE {
            for (script, expect) in CASES {
                let got = rt.eval(&format!("(() => {{ const a = {made}; return eval({script:?}); }})()"), "holes.js").unwrap_or_else(|e| panic!("{made}: {script} threw {e}"));
                assert_eq!(rt.text(&got), expect, "{made}: {script}");
            }
        }
    });
}

/// Eight times the elements take about eight times as long; were each change to go over the array, it would be 64 times.
#[test]
fn changes_of_length_take_time_in_proportion() {
    let platform = Holes::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = Holes::runtime(set, Executor::default()).expect("runtime");
        let run = |made: &str, change: &str| {
            let time = |n: usize| {
                let script = format!("(() => {{ const a = {made}; for (let i = 0; i < {n}; i++) a.push(i); {change}; return a.length; }})()", change = change.replace('N', &n.to_string()));
                (0..3)
                    .map(|_| {
                        let start = std::time::Instant::now();
                        let got = rt.eval(&script, "holes.js").expect("a length");
                        assert_eq!(rt.text(&got), "1");
                        start.elapsed()
                    })
                    .min()
                    .unwrap_or(Duration::MAX)
            };
            let (few, many) = (time(1000), time(8000));
            assert!(many < few * 24, "{made}, {change}: 1000 in {few:?}, 8000 in {many:?}");
        };
        for made in MADE {
            run(made, "for (let i = 0; i < N; i++) a.pop()");
            run(made, "a.length = 1");
        }
    });
}

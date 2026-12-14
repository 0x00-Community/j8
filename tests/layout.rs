// Executor::threaded, the interpreter's dispatch loop, is pinned to the start of a page so that its speed does not
// change with unrelated changes elsewhere in a binary; crates/j8executor/src/threaded.rs explains how. This fails as
// soon as a change breaks the pin. The address is taken at run time, after the loader has placed the binary.

#[cfg(any(all(target_vendor = "apple", target_arch = "aarch64"), target_os = "linux"))]
const PIN: usize = 16 << 10;
#[cfg(any(all(target_vendor = "apple", target_arch = "x86_64"), target_os = "windows"))]
const PIN: usize = 4 << 10;

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "windows"))]
#[test]
fn the_dispatch_loop_starts_on_a_page_boundary() {
    let at = j8executor::Executor::threaded as *const () as usize;
    assert_eq!(at % PIN, 0, "Executor::threaded at {at:#x} is not {PIN}-byte aligned");
}

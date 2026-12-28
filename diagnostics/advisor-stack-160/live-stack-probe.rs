// Added only to the separate Windows diagnostic measurement build.
// Microsoft GetCurrentThreadStackLimits returns the system-allocated current
// thread's stack bounds. Read RSP on x64 and report only differences if it is
// inside the returned region. The probe's own small frame is included; these
// are checkpoint measurements, not exact entire-run stack high-water values.
// Direct stderr WriteFile avoids libtest's formatter/capture stack overhead.
#[cfg(all(test, target_os = "windows", target_arch = "x86_64"))]
#[inline(never)]
pub(crate) fn diagnostic_stack_probe(stage: &'static str) {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
        fn GetCurrentThreadId() -> u32;
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn WriteFile(handle: *mut c_void, bytes: *const c_void, len: u32,
                     written: *mut u32, overlapped: *mut c_void) -> i32;
    }
    fn put(buf: &mut [u8; 256], n: &mut usize, bytes: &[u8]) {
        if let Some(end) = n.checked_add(bytes.len()).filter(|end| *end <= buf.len()) {
            buf[*n..end].copy_from_slice(bytes);
            *n = end;
        }
    }
    fn number(buf: &mut [u8; 256], n: &mut usize, mut value: usize) {
        let mut digits = [0u8; 20];
        let mut start = digits.len();
        loop {
            start -= 1;
            digits[start] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 { break; }
        }
        put(buf, n, &digits[start..]);
    }
    let (mut low, mut high) = (0usize, 0usize);
    let sp: usize;
    let tid;
    unsafe {
        GetCurrentThreadStackLimits(&mut low, &mut high);
        core::arch::asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack, preserves_flags));
        tid = GetCurrentThreadId();
    }
    let mut buf = [0u8; 256];
    let mut n = 0usize;
    put(&mut buf, &mut n, b"ADVISOR_STACK_TRACE stage=");
    put(&mut buf, &mut n, stage.as_bytes());
    put(&mut buf, &mut n, b" tid=");
    number(&mut buf, &mut n, tid as usize);
    // Do not subtract or print addresses when out of the system stack region.
    if low < high && low <= sp && sp <= high {
        put(&mut buf, &mut n, b" span=");
        number(&mut buf, &mut n, high - low);
        put(&mut buf, &mut n, b" used=");
        number(&mut buf, &mut n, high - sp);
        put(&mut buf, &mut n, b" remaining=");
        number(&mut buf, &mut n, sp - low);
    } else {
        put(&mut buf, &mut n, b" outside_system_stack=1");
    }
    put(&mut buf, &mut n, b"\n");
    let mut written = 0u32;
    unsafe {
        let handle = GetStdHandle((-12i32) as u32); // STD_ERROR_HANDLE
        if !handle.is_null() && handle as isize != -1 {
            let _ = WriteFile(handle, buf.as_ptr().cast(), n as u32,
                              &mut written, std::ptr::null_mut());
        }
    }
}

use std::ffi::{CStr, c_char};

unsafe extern "C" {
    fn furica_select_path(
        directory: bool,
        current: *const c_char,
        title: *const c_char,
    ) -> *mut c_char;
    fn furica_release_path(path: *mut c_char);
}

/// Called on the main thread. Swift consumes both strings synchronously.
pub fn select_path(
    directory: bool,
    current: &CStr,
    title: &CStr,
) -> Result<Option<String>, String> {
    let path = unsafe { furica_select_path(directory, current.as_ptr(), title.as_ptr()) };
    if path.is_null() {
        return Ok(None);
    }
    // Copy the result before releasing it through the matching native allocator.
    let result = unsafe { CStr::from_ptr(path) }
        .to_str()
        .map(|path| Some(path.to_owned()))
        .map_err(|_| "无法读取所选路径".to_owned());
    unsafe { furica_release_path(path) };
    result
}

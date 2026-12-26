//! Store the whole provider record under the signed-in Windows user's DPAPI key.
use super::{memory::dir, provider::Settings};
use std::{
    ffi::c_void,
    fs,
    ptr::{null, null_mut},
};
#[repr(C)]
struct Blob {
    size: u32,
    data: *mut u8,
}
#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        input: *const Blob,
        desc: *const u16,
        entropy: *const Blob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        output: *mut Blob,
    ) -> i32;
    fn CryptUnprotectData(
        input: *const Blob,
        desc: *mut *mut u16,
        entropy: *const Blob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        output: *mut Blob,
    ) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
}
pub(crate) fn protect(mut data: Vec<u8>, encrypt: bool) -> Result<Vec<u8>, String> {
    if data.is_empty() || data.len() > 262144 {
        return Err("Invalid Brain settings size".into());
    }
    let input = Blob {
        size: data.len() as u32,
        data: data.as_mut_ptr(),
    };
    let mut output = Blob {
        size: 0,
        data: null_mut(),
    };
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                null(),
                null(),
                null_mut(),
                null_mut(),
                1,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null_mut(),
                null_mut(),
                1,
                &mut output,
            )
        };
        data.fill(0);
        if ok == 0 || output.data.is_null() {
            return Err("Windows could not access encrypted Brain settings".into());
        }
        let slice = std::slice::from_raw_parts_mut(output.data, output.size as usize);
        let result = slice.to_vec();
        slice.fill(0);
        LocalFree(output.data.cast());
        Ok(result)
    }
}
pub fn load() -> Result<Settings, String> {
    let path = dir().join("providers.dpapi");
    if !path.try_exists().map_err(|_| "Cannot inspect provider storage")? {
        return Ok(Settings::default());
    }
    let mut data = protect(
        fs::read(path).map_err(|_| "Cannot read Brain settings")?,
        false,
    )?;
    let parsed = serde_json::from_slice(&data).map_err(|_| "Cannot decode Brain settings".into());
    data.fill(0);
    parsed
}
pub fn save(cfg: &Settings) -> Result<(), String> {
    fs::create_dir_all(dir()).map_err(|_| "Cannot create Brain folder")?;
    load().map_err(|_| "Existing provider settings unreadable. Save blocked to preserve them.")?;
    let data = protect(
        serde_json::to_vec(cfg).map_err(|_| "Cannot encode settings")?,
        true,
    )?;
    let temp = dir().join("providers.tmp");
    fs::write(&temp, data)
        .and_then(|_| fs::rename(temp, dir().join("providers.dpapi")))
        .map_err(|_| "Cannot save Brain settings".into())
}

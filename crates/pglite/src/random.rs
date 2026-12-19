use crate::error::Error;

pub(crate) fn fill_random(buf: &mut [u8]) -> Result<(), Error> {
    #[cfg(unix)]
    {
        use std::io::Read as _;
        let mut source = std::fs::File::open("/dev/urandom").map_err(Error::Io)?;
        source.read_exact(buf).map_err(Error::Io)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptGenRandom(
                alg: *mut std::ffi::c_void,
                buf: *mut u8,
                len: u32,
                flags: u32,
            ) -> i32;
        }
        let status =
            unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, 2) };
        if status < 0 {
            return Err(Error::Protocol(format!(
                "BCryptGenRandom failed with status {status:#x}"
            )));
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = buf;
        Err(Error::Protocol(
            "no supported randomness source on this platform".into(),
        ))
    }
}

pub(crate) fn hex_token(bytes: usize) -> Result<String, Error> {
    let mut buf = vec![0u8; bytes];
    fill_random(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

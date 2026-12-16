use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::error::Error;

type HmacSha256 = Hmac<Sha256>;

const SCRAM_ITERATIONS: u32 = 100_000;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const KEY_LEN: usize = 32;

pub(crate) struct ScramCredentials {
    username: String,
    salt: [u8; SALT_LEN],
    iterations: u32,
    stored_key: [u8; KEY_LEN],
    server_key: [u8; KEY_LEN],
}

impl std::fmt::Debug for ScramCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScramCredentials")
            .field("username", &self.username)
            .field("iterations", &self.iterations)
            .finish_non_exhaustive()
    }
}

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

pub(crate) fn generate_password() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    fill_random(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; KEY_LEN] {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; KEY_LEN] {
    let mut block = Vec::with_capacity(salt.len() + 4);
    block.extend_from_slice(salt);
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &block);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for i in 0..KEY_LEN {
            out[i] ^= u[i];
        }
    }
    out
}

fn sha256(data: &[u8]) -> [u8; KEY_LEN] {
    Sha256::digest(data).into()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn auth_failed() -> Error {
    Error::Protocol("SCRAM authentication failed".into())
}

fn auth_failed_reason(reason: &str) -> Error {
    eprintln!("[pglite-gateway] SCRAM rejected: {reason}");
    auth_failed()
}

pub(crate) fn parse_attribute<'a>(message: &'a str, name: &str) -> Option<&'a str> {
    message.split(',').find_map(|attr| attr.strip_prefix(name))
}

impl ScramCredentials {
    pub(crate) fn new(username: &str, password: &[u8]) -> Result<Self, Error> {
        let mut salt = [0u8; SALT_LEN];
        fill_random(&mut salt)?;
        Ok(Self::from_parts(
            username.to_string(),
            salt,
            SCRAM_ITERATIONS,
            password,
        ))
    }

    fn from_parts(
        username: String,
        salt: [u8; SALT_LEN],
        iterations: u32,
        password: &[u8],
    ) -> Self {
        let salted = pbkdf2_sha256(password, &salt, iterations);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key = sha256(&client_key);
        let server_key = hmac_sha256(&salted, b"Server Key");
        Self {
            username,
            salt,
            iterations,
            stored_key,
            server_key,
        }
    }

    pub(crate) fn username(&self) -> &str {
        &self.username
    }

    pub(crate) fn server_first(&self, client_nonce: &str) -> Result<(String, String), Error> {
        let mut nonce = [0u8; NONCE_LEN];
        fill_random(&mut nonce)?;
        let full_nonce = format!("{client_nonce}{}", B64.encode(nonce));
        let server_first = format!(
            "r={full_nonce},s={},i={}",
            B64.encode(self.salt),
            self.iterations
        );
        Ok((server_first, full_nonce))
    }

    pub(crate) fn verify_client_final(
        &self,
        client_first_bare: &str,
        server_first: &str,
        expected_nonce: &str,
        client_final: &str,
    ) -> Result<String, Error> {
        let authenticated_user = parse_attribute(client_first_bare, "n=")
            .ok_or_else(|| auth_failed_reason("missing username attribute"))?
            .replace("=2C", ",")
            .replace("=3D", "=");
        if !authenticated_user.is_empty() && authenticated_user != self.username {
            return Err(auth_failed_reason("username mismatch"));
        }
        let (without_proof, proof_b64) = client_final
            .split_once(",p=")
            .ok_or_else(|| auth_failed_reason("missing proof attribute"))?;
        if parse_attribute(without_proof, "c=") != Some("biws") {
            return Err(auth_failed_reason("channel binding mismatch"));
        }
        if parse_attribute(without_proof, "r=") != Some(expected_nonce) {
            return Err(auth_failed_reason("nonce mismatch"));
        }
        let proof = B64
            .decode(proof_b64)
            .map_err(|_| auth_failed_reason("proof is not base64"))?;
        if proof.len() != KEY_LEN {
            return Err(auth_failed_reason("proof has wrong length"));
        }
        let auth_message = format!("{client_first_bare},{server_first},{without_proof}");
        let client_signature = hmac_sha256(&self.stored_key, auth_message.as_bytes());
        let mut recovered_client_key = [0u8; KEY_LEN];
        for i in 0..KEY_LEN {
            recovered_client_key[i] = proof[i] ^ client_signature[i];
        }
        if !constant_time_eq(&sha256(&recovered_client_key), &self.stored_key) {
            return Err(auth_failed_reason("client proof mismatch"));
        }
        let server_signature = hmac_sha256(&self.server_key, auth_message.as_bytes());
        Ok(format!("v={}", B64.encode(server_signature)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn pbkdf2_matches_known_vector() {
        let derived = pbkdf2_sha256(b"password", b"salt", 1);
        assert_eq!(
            hex(&derived),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
    }

    #[test]
    fn hmac_matches_rfc4231_case1() {
        let mac = hmac_sha256(&[0x0bu8; 20], b"Hi There");
        assert_eq!(
            hex(&mac),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn client_proof_roundtrip_and_rejections() {
        let salt: [u8; SALT_LEN] = [7u8; SALT_LEN];
        let iterations = 4096;
        let password = b"correct horse battery staple";
        let creds = ScramCredentials::from_parts("postgres".into(), salt, iterations, password);

        let client_nonce = "rOprNGfwEbeRWgbNEkqO";
        let client_first_bare = format!("n=postgres,r={client_nonce}");
        let (server_first, full_nonce) = creds.server_first(client_nonce).unwrap();

        // Act as an independent client: derive keys from the wire salt.
        let salt_b64 = parse_attribute(&server_first, "s=").unwrap().to_string();
        let wire_salt = B64.decode(salt_b64).unwrap();
        let wire_iterations: u32 = parse_attribute(&server_first, "i=")
            .unwrap()
            .parse()
            .unwrap();
        let salted = pbkdf2_sha256(password, &wire_salt, wire_iterations);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key = sha256(&client_key);
        let server_key = hmac_sha256(&salted, b"Server Key");
        let without_proof = format!("c=biws,r={full_nonce}");
        let auth_message = format!("{client_first_bare},{server_first},{without_proof}");
        let client_signature = hmac_sha256(&stored_key, auth_message.as_bytes());
        let mut proof = [0u8; KEY_LEN];
        for i in 0..KEY_LEN {
            proof[i] = client_key[i] ^ client_signature[i];
        }
        let client_final = format!("{without_proof},p={}", B64.encode(proof));

        let server_final = creds
            .verify_client_final(
                &client_first_bare,
                &server_first,
                &full_nonce,
                &client_final,
            )
            .unwrap();
        let expected = format!(
            "v={}",
            B64.encode(hmac_sha256(&server_key, auth_message.as_bytes()))
        );
        assert_eq!(server_final, expected);

        // Wrong password proof must be rejected.
        let wrong_final = format!("{without_proof},p={}", B64.encode([9u8; KEY_LEN]));
        assert!(creds
            .verify_client_final(&client_first_bare, &server_first, &full_nonce, &wrong_final)
            .is_err());

        // Wrong username must be rejected.
        let other_bare = format!("n=alice,r={client_nonce}");
        assert!(creds
            .verify_client_final(&other_bare, &server_first, &full_nonce, &client_final)
            .is_err());

        // Empty username (tokio-postgres style) verifies against the
        // startup-packet user when the proof is computed over that bare.
        let empty_bare = format!("n=,r={client_nonce}");
        let empty_auth = format!("{empty_bare},{server_first},{without_proof}");
        let empty_sig = hmac_sha256(&stored_key, empty_auth.as_bytes());
        let mut empty_proof = [0u8; KEY_LEN];
        for i in 0..KEY_LEN {
            empty_proof[i] = client_key[i] ^ empty_sig[i];
        }
        let empty_final = format!("{without_proof},p={}", B64.encode(empty_proof));
        assert!(creds
            .verify_client_final(&empty_bare, &server_first, &full_nonce, &empty_final)
            .is_ok());

        // Wrong nonce must be rejected.
        assert!(creds
            .verify_client_final(&client_first_bare, &server_first, "bogus", &client_final)
            .is_err());
    }
}

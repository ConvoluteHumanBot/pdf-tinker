//! PKCS#11 tokens (HSMs, smart cards, USB tokens) as signing keys
//! (feature `pkcs11`).

use std::path::Path;
use std::sync::Mutex;

use cryptoki::context::{CInitializeArgs, Pkcs11};
use cryptoki::mechanism::Mechanism;
use cryptoki::object::{Attribute, AttributeType, KeyType, ObjectClass, ObjectHandle};
use cryptoki::session::{Session, UserType};
use cryptoki::types::AuthPin;
use der::Decode;

use super::keys::{DigestAlgorithm, KeyAlgorithm, RawSigner, crypto_err, oid};
use crate::error::{Error, Result};

/// A private key held by a PKCS#11 token. The key never leaves the token:
/// only the data to sign is sent to it.
///
/// ```no_run
/// use pdfrs::sign::pades::{Certificate, CmsSigner, Pkcs11Signer};
/// let key = Pkcs11Signer::open("/usr/lib/softhsm/libsofthsm2.so", Some("my-token"), "1234", "signing-key")?;
/// let chain = Certificate::from_pem(&std::fs::read_to_string("chain.pem")?)?;
/// let signer = CmsSigner::new(key, chain)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct Pkcs11Signer {
    session: Mutex<Session>,
    key: ObjectHandle,
    algorithm: KeyAlgorithm,
    max_signature_len: usize,
    // Keeps the module loaded for as long as the session lives.
    _module: Pkcs11,
}

impl std::fmt::Debug for Pkcs11Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pkcs11Signer")
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

impl Pkcs11Signer {
    /// Loads the PKCS#11 `module`, opens the token with label `token_label`
    /// (or the first slot with a token), logs in with `pin` and selects the
    /// private key labelled `key_label`.
    pub fn open(module: impl AsRef<Path>, token_label: Option<&str>, pin: &str, key_label: &str) -> Result<Self> {
        let pkcs11 = Pkcs11::new(module.as_ref()).map_err(crypto_err)?;
        pkcs11.initialize(CInitializeArgs::OsThreads).map_err(crypto_err)?;
        let slots = pkcs11.get_slots_with_token().map_err(crypto_err)?;
        let slot = match token_label {
            None => slots.first().copied(),
            Some(label) => slots
                .iter()
                .copied()
                .find(|s| pkcs11.get_token_info(*s).is_ok_and(|info| info.label().trim() == label)),
        }
        .ok_or_else(|| Error::Crypto("PKCS#11 token not found".into()))?;
        let session = pkcs11.open_ro_session(slot).map_err(crypto_err)?;
        session
            .login(UserType::User, Some(&AuthPin::from(pin.to_owned())))
            .map_err(crypto_err)?;
        let key = *session
            .find_objects(&[
                Attribute::Class(ObjectClass::PRIVATE_KEY),
                Attribute::Label(key_label.as_bytes().to_vec()),
            ])
            .map_err(crypto_err)?
            .first()
            .ok_or_else(|| Error::Crypto(format!("PKCS#11 private key {key_label:?} not found")))?;
        let attrs = session
            .get_attributes(
                key,
                &[
                    AttributeType::KeyType,
                    AttributeType::EcParams,
                    AttributeType::ModulusBits,
                ],
            )
            .map_err(crypto_err)?;
        let key_type = attrs.iter().find_map(|a| match a {
            Attribute::KeyType(t) => Some(*t),
            _ => None,
        });
        let algorithm = match key_type {
            Some(KeyType::RSA) => KeyAlgorithm::Rsa,
            Some(KeyType::EC) => {
                let params = attrs
                    .iter()
                    .find_map(|a| match a {
                        Attribute::EcParams(p) => Some(p.clone()),
                        _ => None,
                    })
                    .ok_or_else(|| Error::Crypto("EC key without curve parameters".into()))?;
                match const_oid::ObjectIdentifier::from_der(&params).map_err(crypto_err)? {
                    oid::SECP256R1 => KeyAlgorithm::EcdsaP256,
                    oid::SECP384R1 => KeyAlgorithm::EcdsaP384,
                    other => return Err(Error::Crypto(format!("unsupported curve {other}"))),
                }
            }
            _ => return Err(Error::Crypto("unsupported PKCS#11 key type".into())),
        };
        // RSA signatures are as long as the modulus (if the token tells it).
        let modulus_bits = attrs.iter().find_map(|a| match a {
            Attribute::ModulusBits(bits) => Some(usize::from(*bits)),
            _ => None,
        });
        let max_signature_len = match (algorithm, modulus_bits) {
            (KeyAlgorithm::Rsa, Some(bits)) if bits > 0 => bits.div_ceil(8),
            _ => algorithm.max_signature_len(),
        };
        Ok(Pkcs11Signer {
            session: Mutex::new(session),
            key,
            algorithm,
            max_signature_len,
            _module: pkcs11,
        })
    }
}

impl RawSigner for Pkcs11Signer {
    fn algorithm(&self) -> KeyAlgorithm {
        self.algorithm
    }

    fn max_signature_len(&self) -> usize {
        self.max_signature_len
    }

    fn sign_raw(&self, message: &[u8], digest: DigestAlgorithm) -> Result<Vec<u8>> {
        let session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        match self.algorithm {
            KeyAlgorithm::Rsa => {
                let mechanism = match digest {
                    DigestAlgorithm::Sha256 => Mechanism::Sha256RsaPkcs,
                    DigestAlgorithm::Sha384 => Mechanism::Sha384RsaPkcs,
                    DigestAlgorithm::Sha512 => Mechanism::Sha512RsaPkcs,
                };
                session.sign(&mechanism, self.key, message).map_err(crypto_err)
            }
            KeyAlgorithm::EcdsaP256 | KeyAlgorithm::EcdsaP384 => {
                // CKM_ECDSA signs a hash and returns r || s; CMS wants DER.
                let hash = digest.digest(&[message]);
                let raw = session.sign(&Mechanism::Ecdsa, self.key, &hash).map_err(crypto_err)?;
                let der = if self.algorithm == KeyAlgorithm::EcdsaP256 {
                    p256::ecdsa::Signature::from_slice(&raw)
                        .map_err(crypto_err)?
                        .to_der()
                        .as_bytes()
                        .to_vec()
                } else {
                    p384::ecdsa::Signature::from_slice(&raw)
                        .map_err(crypto_err)?
                        .to_der()
                        .as_bytes()
                        .to_vec()
                };
                Ok(der)
            }
        }
    }
}

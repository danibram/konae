use crate::bridge::Bridge;
use anyhow::Result;
use konae_functions_executor::webcrypto::{self, CryptoError};
pub(crate) use konae_functions_executor::webcrypto::Keys;
use wasmtime::{StoreContextMut, component::Linker};

fn request<T>(
    store: &mut StoreContextMut<'_, Bridge>,
    run: impl FnOnce(&mut Keys) -> std::result::Result<T, CryptoError>,
) -> Result<(std::result::Result<T, String>,)> {
    store.data().check()?;
    anyhow::ensure!(store.data().request.is_some(), "request capability expired");
    let reply = run(&mut store.data_mut().crypto);
    store.data().check()?;
    Ok((reply.map_err(str::to_owned),))
}

pub(crate) fn link(linker: &mut Linker<Bridge>) -> Result<()> {
    let mut host = linker.instance("konae:worker/crypto")?;
    host.func_wrap("digest", |mut store, (name, data): (String, Vec<u8>)| {
        request(&mut store, |_| webcrypto::digest(&name, &data))
    })?;
    host.func_wrap("random-bytes", |mut store, (length,): (u32,)| {
        request(&mut store, |_| webcrypto::random_bytes(length))
    })?;
    host.func_wrap(
        "import-key",
        |mut store, (options, bytes): (String, Vec<u8>)| {
            request(&mut store, |keys| keys.import(&options, bytes))
        },
    )?;
    host.func_wrap("export-key", |mut store, (id, format): (u32, String)| {
        request(&mut store, |keys| keys.export(id, &format))
    })?;
    host.func_wrap(
        "sign",
        |mut store, (id, algorithm, hash, salt, data): (u32, String, String, u32, Vec<u8>)| {
            request(&mut store, |keys| keys.sign(id, &algorithm, &hash, salt, &data))
        },
    )?;
    host.func_wrap(
        "verify",
        |mut store,
         (id, algorithm, hash, salt, data, signature): (
            u32,
            String,
            String,
            u32,
            Vec<u8>,
            Vec<u8>,
        )| {
            request(&mut store, |keys| {
                keys.verify(id, &algorithm, &hash, salt, &data, &signature)
            })
        },
    )?;
    Ok(())
}

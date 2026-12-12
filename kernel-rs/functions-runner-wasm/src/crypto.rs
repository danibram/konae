use crate::bridge::Bridge;
use anyhow::Result;
pub(crate) use konae_functions_executor::webcrypto::Keys;
use konae_functions_executor::webcrypto::{self, CryptoError};
use wasmtime::{
    AsContext, StoreContextMut,
    component::{Linker, WasmList},
};

fn request<T>(
    mut store: StoreContextMut<'_, Bridge>,
    run: impl FnOnce(&mut StoreContextMut<'_, Bridge>) -> std::result::Result<T, CryptoError>,
) -> Result<(std::result::Result<T, String>,)> {
    store.data().check()?;
    anyhow::ensure!(store.data().request.is_some(), "request capability expired");
    let reply = run(&mut store);
    store.data().check()?;
    Ok((reply.map_err(str::to_owned),))
}

pub(crate) fn link(linker: &mut Linker<Bridge>) -> Result<()> {
    let mut host = linker.instance("konae:worker/crypto")?;
    // Synchronous crypto can borrow the guest's bytes until the import returns.
    // Key import still owns and zeroizes its copy of the key material.
    host.func_wrap("digest", |store, (name, data): (String, WasmList<u8>)| {
        request(store, |ctx| {
            webcrypto::digest(&name, data.as_le_slice(ctx.as_context()))
        })
    })?;
    host.func_wrap("random-bytes", |store, (length,): (u32,)| {
        request(store, |_| webcrypto::random_bytes(length))
    })?;
    host.func_wrap(
        "import-key",
        |store, (options, bytes): (String, Vec<u8>)| {
            request(store, |ctx| ctx.data_mut().crypto.import(&options, bytes))
        },
    )?;
    host.func_wrap("export-key", |store, (id, format): (u32, String)| {
        request(store, |ctx| ctx.data().crypto.export(id, &format))
    })?;
    host.func_wrap(
        "sign",
        |store, (id, algorithm, hash, salt, data): (u32, String, String, u32, WasmList<u8>)| {
            request(store, |ctx| {
                ctx.data().crypto.sign(
                    id,
                    &algorithm,
                    &hash,
                    salt,
                    data.as_le_slice(ctx.as_context()),
                )
            })
        },
    )?;
    host.func_wrap(
        "verify",
        |store,
         (id, algorithm, hash, salt, data, signature): (
            u32,
            String,
            String,
            u32,
            WasmList<u8>,
            WasmList<u8>,
        )| {
            request(store, |ctx| {
                ctx.data().crypto.verify(
                    id,
                    &algorithm,
                    &hash,
                    salt,
                    data.as_le_slice(ctx.as_context()),
                    signature.as_le_slice(ctx.as_context()),
                )
            })
        },
    )?;
    Ok(())
}

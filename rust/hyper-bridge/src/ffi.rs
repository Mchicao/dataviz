use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use crate::engine;
use crate::registry::Registry;

const ABI_VERSION: u32 = 1;
const DONE: i32 = 0;
const FAILED: i32 = 1;
const INVALID: i32 = 2;

const _: () = assert!(cfg!(panic = "unwind"));

static BUFFERS: Registry<Vec<u8>> = Registry::new();

fn store(bytes: Vec<u8>) -> u64 {
    if bytes.is_empty() {
        0
    } else {
        BUFFERS.insert(bytes)
    }
}

unsafe fn answer(reply: *mut u64, action: impl FnOnce() -> Result<Vec<u8>, String>) -> i32 {
    if reply.is_null() {
        return INVALID;
    }
    let outcome = catch_unwind(AssertUnwindSafe(action))
        .unwrap_or_else(|_| Err("internal error: the Hyper client panicked".to_owned()));
    let (status, bytes) = match outcome {
        Ok(bytes) => (DONE, bytes),
        Err(message) => (FAILED, message.into_bytes()),
    };
    unsafe { reply.write_unaligned(store(bytes)) };
    status
}

unsafe fn bytes_at<'a>(data: *const u8, size: usize) -> Result<&'a [u8], String> {
    if size == 0 {
        return Ok(&[]);
    }
    if data.is_null() || isize::try_from(size).is_err() {
        return Err("invalid operation: an argument has no readable memory".to_owned());
    }
    Ok(unsafe { std::slice::from_raw_parts(data, size) })
}

unsafe fn text_at<'a>(data: *const u8, size: usize) -> Result<&'a str, String> {
    std::str::from_utf8(unsafe { bytes_at(data, size) }?)
        .map_err(|_| "invalid operation: an argument is not UTF-8 text".to_owned())
}

fn split_text(bytes: &[u8]) -> Option<(String, &[u8])> {
    let (size, rest) = bytes.split_first_chunk::<4>()?;
    let size = usize::try_from(u32::from_le_bytes(*size)).ok()?;
    let (text, rest) = rest.split_at_checked(size)?;
    Some((String::from_utf8(text.to_vec()).ok()?, rest))
}

fn read_parameters(mut bytes: &[u8]) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let (name, rest) = split_text(bytes)?;
        let (value, rest) = split_text(rest)?;
        out.push((name, value));
        bytes = rest;
    }
    Some(out)
}

#[unsafe(no_mangle)]
pub extern "C" fn dv_hyper_abi_version() -> u32 {
    ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn dv_hyper_buffer_size(buffer: u64) -> u64 {
    BUFFERS
        .with(buffer, |bytes| bytes.len() as u64)
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_buffer_read(
    buffer: u64,
    offset: u64,
    out: *mut u8,
    size: usize,
) -> u64 {
    if out.is_null() {
        return 0;
    }
    BUFFERS
        .with(buffer, |bytes| {
            let rest = usize::try_from(offset)
                .ok()
                .and_then(|start| bytes.get(start..))
                .unwrap_or_default();
            let count = rest.len().min(size);
            unsafe { std::ptr::copy_nonoverlapping(rest.as_ptr(), out, count) };
            count as u64
        })
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn dv_hyper_buffer_free(buffer: u64) {
    drop(BUFFERS.remove(buffer));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_start(
    hyperd_path: *const u8,
    hyperd_path_size: usize,
    parameters: *const u8,
    parameters_size: usize,
    reply: *mut u64,
) -> i32 {
    unsafe {
        answer(reply, || {
            let path = text_at(hyperd_path, hyperd_path_size)?;
            let parameters = read_parameters(bytes_at(parameters, parameters_size)?)
                .ok_or("invalid operation: the Hyper parameters are malformed")?;
            engine::start(path, &parameters)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_stop(process: u64, timeout_seconds: u64, reply: *mut u64) -> i32 {
    unsafe {
        answer(reply, || {
            engine::stop(process, Duration::from_secs(timeout_seconds))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_connect(
    process: u64,
    path: *const u8,
    path_size: usize,
    reply: *mut u64,
) -> i32 {
    unsafe {
        answer(reply, || {
            engine::connect(process, text_at(path, path_size)?)
        })
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dv_hyper_disconnect(connection: u64) {
    let _ = catch_unwind(|| engine::disconnect(connection));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_schema_names(connection: u64, reply: *mut u64) -> i32 {
    unsafe { answer(reply, || engine::schema_names(connection)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_table_names(
    connection: u64,
    schema: *const u8,
    schema_size: usize,
    reply: *mut u64,
) -> i32 {
    unsafe {
        answer(reply, || {
            engine::table_names(connection, text_at(schema, schema_size)?)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_columns(
    connection: u64,
    schema: *const u8,
    schema_size: usize,
    table: *const u8,
    table_size: usize,
    reply: *mut u64,
) -> i32 {
    unsafe {
        answer(reply, || {
            engine::columns(
                connection,
                text_at(schema, schema_size)?,
                text_at(table, table_size)?,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_count(
    connection: u64,
    sql: *const u8,
    sql_size: usize,
    reply: *mut u64,
) -> i32 {
    unsafe { answer(reply, || engine::count(connection, text_at(sql, sql_size)?)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_execute(
    connection: u64,
    sql: *const u8,
    sql_size: usize,
    reply: *mut u64,
) -> i32 {
    unsafe {
        answer(reply, || {
            engine::execute(connection, text_at(sql, sql_size)?)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_query(
    connection: u64,
    sql: *const u8,
    sql_size: usize,
    reply: *mut u64,
) -> i32 {
    unsafe { answer(reply, || engine::query(connection, text_at(sql, sql_size)?)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_open_spill(
    path: *const u8,
    path_size: usize,
    batch_rows: u64,
    reply: *mut u64,
) -> i32 {
    unsafe {
        answer(reply, || {
            let batch_rows = usize::try_from(batch_rows)
                .ok()
                .filter(|rows| *rows > 0)
                .ok_or("invalid operation: the batch size is out of range")?;
            engine::open_spill(text_at(path, path_size)?, batch_rows)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dv_hyper_next(cursor: u64, reply: *mut u64) -> i32 {
    unsafe { answer(reply, || engine::next_batch(cursor)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn dv_hyper_close(cursor: u64) {
    let _ = catch_unwind(|| engine::close_cursor(cursor));
}

#[cfg(test)]
mod live_tests;

#[cfg(test)]
mod tests {
    use std::ptr::{null, null_mut};

    use super::*;

    pub fn call(entry: impl FnOnce(*mut u64) -> i32) -> Result<Vec<u8>, String> {
        let mut reply = 0;
        let status = entry(&mut reply);
        let mut out = vec![0; usize::try_from(dv_hyper_buffer_size(reply)).expect("size")];
        let copied = unsafe { dv_hyper_buffer_read(reply, 0, out.as_mut_ptr(), out.len()) };
        assert_eq!(copied, out.len() as u64);
        dv_hyper_buffer_free(reply);
        assert_eq!(dv_hyper_buffer_size(reply), 0);
        match status {
            DONE => Ok(out),
            FAILED => Err(String::from_utf8(out).expect("message")),
            other => panic!("unexpected status {other}"),
        }
    }

    pub fn packed(parameters: &[(&str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        for text in parameters.iter().flat_map(|(name, value)| [name, value]) {
            out.extend(u32::try_from(text.len()).expect("size").to_le_bytes());
            out.extend(text.as_bytes());
        }
        out
    }

    #[test]
    fn unknown_handles_are_refused() {
        let wanted = |kind: &str| Err(format!("invalid operation: the Hyper {kind} is not open"));
        for handle in [0, u64::MAX] {
            unsafe {
                assert_eq!(
                    call(|reply| dv_hyper_stop(handle, 1, reply)),
                    wanted("process")
                );
                assert_eq!(
                    call(|reply| dv_hyper_connect(handle, null(), 0, reply)),
                    wanted("process")
                );
                assert_eq!(
                    call(|reply| dv_hyper_schema_names(handle, reply)),
                    wanted("connection")
                );
                assert_eq!(
                    call(|reply| dv_hyper_query(handle, null(), 0, reply)),
                    wanted("connection")
                );
                assert_eq!(call(|reply| dv_hyper_next(handle, reply)), wanted("result"));
            }
            dv_hyper_disconnect(handle);
            dv_hyper_close(handle);
            dv_hyper_buffer_free(handle);
        }
    }

    #[test]
    fn unreadable_arguments_are_refused() {
        unsafe {
            assert_eq!(dv_hyper_next(0, null_mut()), INVALID);
            assert_eq!(
                call(|reply| dv_hyper_count(1, null(), 5, reply)),
                Err("invalid operation: an argument has no readable memory".to_owned())
            );
            let broken = [0xffu8];
            assert_eq!(
                call(|reply| dv_hyper_execute(1, broken.as_ptr(), 1, reply)),
                Err("invalid operation: an argument is not UTF-8 text".to_owned())
            );
            assert_eq!(
                call(|reply| dv_hyper_start(null(), 0, broken.as_ptr(), 1, reply)),
                Err("invalid operation: the Hyper parameters are malformed".to_owned())
            );
            assert_eq!(
                call(|reply| dv_hyper_open_spill(null(), 0, 0, reply)),
                Err("invalid operation: the batch size is out of range".to_owned())
            );
        }
    }

    #[test]
    fn a_missing_program_keeps_the_client_message() {
        let path = "/no/such/hyperd";
        let found =
            call(|reply| unsafe { dv_hyper_start(path.as_ptr(), path.len(), null(), 0, reply) });
        assert_eq!(
            found,
            Err(format!(
                "configuration error: Hyper executable not found at: {path}"
            ))
        );
    }

    #[test]
    fn a_panic_becomes_an_error() {
        let found = call(|reply| unsafe { answer(reply, || panic!("synthetic failure")) });
        assert_eq!(
            found,
            Err("internal error: the Hyper client panicked".to_owned())
        );
    }

    #[test]
    fn buffers_are_read_within_their_bounds() {
        let buffer = store(vec![1, 2, 3, 4, 5]);
        let mut out = [9u8; 4];
        unsafe {
            assert_eq!(dv_hyper_buffer_read(buffer, 0, null_mut(), 5), 0);
            assert_eq!(dv_hyper_buffer_read(buffer, 3, out.as_mut_ptr(), 4), 2);
            assert_eq!(out, [4, 5, 9, 9]);
            assert_eq!(dv_hyper_buffer_read(buffer, 5, out.as_mut_ptr(), 4), 0);
            assert_eq!(
                dv_hyper_buffer_read(buffer, u64::MAX, out.as_mut_ptr(), 4),
                0
            );
            dv_hyper_buffer_free(buffer);
            assert_eq!(dv_hyper_buffer_read(buffer, 0, out.as_mut_ptr(), 4), 0);
        }
        assert_eq!(store(Vec::new()), 0);
    }

    #[test]
    fn parameters_are_length_checked() {
        let bytes = packed(&[("language", "en_US"), ("no_password", "")]);
        let found = read_parameters(&bytes).expect("parameters");
        assert_eq!(found[0], ("language".to_owned(), "en_US".to_owned()));
        assert_eq!(found[1], ("no_password".to_owned(), String::new()));
        for size in 1..bytes.len() {
            let whole_pair = 4 + "language".len() + 4 + "en_US".len();
            assert_eq!(
                read_parameters(&bytes[..size]).is_some(),
                size == whole_pair
            );
        }
    }
}

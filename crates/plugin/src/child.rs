//! The process that runs a plugin's scripts. It has no files and no network: it reads
//! messages from its input and writes messages to its output, one JSON per line. The
//! other end (`run.rs`) trusts nothing that comes from here.

use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use rquickjs::{
    ArrayBuffer, CatchResultExt, Context, Ctx, Function, Object, Persistent, Runtime, Value,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

const MEMORY: usize = 256 * 1024 * 1024;
const STACK: usize = 4 * 1024 * 1024;

/// The first line of the input.
#[derive(Serialize, Deserialize)]
pub(crate) struct Start {
    pub scripts: Vec<(String, String)>,
    /// `info`, `settings` and `storage`, as the script sees them.
    pub world: String,
    pub request: String,
}

/// Runs to the end of the script. Exits the process.
pub fn main() -> ! {
    // A thread of its own, so the stack is as large as the engine thinks.
    let run = std::thread::Builder::new()
        .stack_size(4 * STACK)
        .spawn(|| serve().is_some());
    let ok = run.is_ok_and(|t| t.join().unwrap_or(false));
    std::process::exit(i32::from(!ok));
}

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    // The other end being gone means nobody waits for an answer.
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        std::process::exit(1);
    }
}

fn fail(detail: &str) {
    let message = detail.lines().next().unwrap_or_default();
    say(&json!({"t":"failed","told":false,"message":message,"detail":detail}).to_string());
}

fn serve() -> Option<()> {
    let mut input = std::io::stdin().lock();
    let mut line = String::new();
    input.read_line(&mut line).ok()?;
    drop(input);
    let start: Start = serde_json::from_str(&line).ok()?;
    drop(line);

    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
        // The other end is gone.
        std::process::exit(1);
    });

    let runtime = Runtime::new().ok()?;
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(STACK);
    let context = Context::full(&runtime).ok()?;

    let world = context.with(|ctx| match world(&ctx, &start) {
        Ok(world) => Some(world),
        Err(detail) => {
            fail(&detail);
            None
        }
    })?;
    loop {
        // A failing job is a promise nobody waits for; the script goes on without it.
        context.with(|ctx| while ctx.drain_jobs().is_err() {});
        let wait = call::<i64>(&context, &world.tick, None)?;
        if wait == 0 {
            continue;
        }
        let line = if wait < 0 {
            rx.recv().ok()?
        } else {
            match rx.recv_timeout(Duration::from_millis(wait.unsigned_abs())) {
                Ok(line) => line,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        };
        call::<()>(&context, &world.reply, Some(line))?;
    }
}

struct World {
    tick: Persistent<Function<'static>>,
    reply: Persistent<Function<'static>>,
}

/// Calls one of the prelude's functions. Errors thrown by a timer end the run.
fn call<T>(context: &Context, f: &Persistent<Function<'static>>, arg: Option<String>) -> Option<T>
where
    T: for<'js> rquickjs::FromJs<'js> + Default,
{
    context.with(|ctx| {
        let f = f.clone().restore(&ctx).ok()?;
        let out: rquickjs::Result<Value> = match arg {
            Some(arg) => f.call((arg,)),
            None => f.call(()),
        };
        match out.catch(&ctx) {
            Ok(v) if v.is_undefined() => Some(T::default()),
            Ok(v) => v.get().ok(),
            Err(e) => {
                fail(&e.to_string());
                None
            }
        }
    })
}

fn world(ctx: &Ctx<'_>, start: &Start) -> Result<World, String> {
    let text = |e: rquickjs::Error| e.to_string();
    let host = host(ctx).map_err(text)?;
    let make: Function = ctx
        .eval(include_str!("prelude.js"))
        .catch(ctx)
        .map_err(|e| e.to_string())?;
    let world: Object = make.call((host,)).catch(ctx).map_err(|e| e.to_string())?;
    let get = |name: &str| world.get::<_, Function>(name);
    get("start")
        .and_then(|f| f.call::<_, ()>((start.world.as_str(),)))
        .catch(ctx)
        .map_err(|e| e.to_string())?;
    for (_, code) in &start.scripts {
        // As a plain script, not a module: that is what plugin bundles are built for.
        let mut options = rquickjs::context::EvalOptions::default();
        options.strict = false;
        ctx.eval_with_options::<Value, _>(code.as_str(), options)
            .catch(ctx)
            .map_err(|e| e.to_string())?;
    }
    get("run")
        .and_then(|f| f.call::<_, Value>((start.request.as_str(),)))
        .catch(ctx)
        .map_err(|e| e.to_string())?;
    let keep = |name: &str| get(name).map(|f| Persistent::save(ctx, f)).map_err(text);
    Ok(World {
        tick: keep("tick")?,
        reply: keep("reply")?,
    })
}

fn parts(u: &Url) -> String {
    let port = u.port().map(|p| p.to_string()).unwrap_or_default();
    let name = u.host_str().unwrap_or_default();
    let host = if port.is_empty() {
        name.to_string()
    } else {
        format!("{name}:{port}")
    };
    let lead = |sign: char, part: Option<&str>| match part {
        Some(p) if !p.is_empty() => format!("{sign}{p}"),
        _ => String::new(),
    };
    json!({
        "href": u.as_str(), "origin": u.origin().ascii_serialization(),
        "protocol": format!("{}:", u.scheme()), "username": u.username(),
        "password": u.password().unwrap_or_default(), "host": host, "hostname": name,
        "port": port, "pathname": u.path(), "search": lead('?', u.query()),
        "hash": lead('#', u.fragment()),
    })
    .to_string()
}

fn set_part(href: &str, part: &str, value: &str) -> Option<String> {
    let mut u = Url::parse(href).ok()?;
    // As in a browser, a part that does not fit leaves the address as it was.
    let filled = |v: &str, sign: char| {
        let v = v.strip_prefix(sign).unwrap_or(v).to_string();
        (!v.is_empty()).then_some(v)
    };
    match part {
        "protocol" => _ = u.set_scheme(value.trim_end_matches(':')),
        "username" => _ = u.set_username(value),
        "password" => _ = u.set_password((!value.is_empty()).then_some(value)),
        "hostname" => _ = u.set_host(Some(value)),
        "host" => {
            let (name, port) = match value.rsplit_once(':') {
                Some((name, port)) if !port.contains(']') => (name, port.parse().ok()),
                _ => (value, None),
            };
            if u.set_host(Some(name)).is_ok() && port.is_some() {
                _ = u.set_port(port);
            }
        }
        "port" => _ = u.set_port(value.parse().ok()),
        "pathname" => u.set_path(value),
        "search" => u.set_query(filled(value, '?').as_deref()),
        "hash" => u.set_fragment(filled(value, '#').as_deref()),
        _ => {}
    }
    Some(parts(&u))
}

/// The few things the prelude cannot do itself. None of them reaches outside.
fn host<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    let host = Object::new(ctx.clone())?;
    let began = Instant::now();
    let bytes = |b: &ArrayBuffer| {
        // SAFETY: copied at once; no script runs while the slice is alive.
        unsafe { b.as_bytes() }
            .map(<[u8]>::to_vec)
            .unwrap_or_default()
    };
    host.set(
        "send",
        Function::new(ctx.clone(), |line: String| say(&line))?,
    )?;
    host.set(
        "now",
        Function::new(ctx.clone(), move || began.elapsed().as_millis() as f64)?,
    )?;
    host.set(
        "encode",
        Function::new(ctx.clone(), |ctx: Ctx<'js>, s: String| {
            ArrayBuffer::new(ctx, s.into_bytes())
        })?,
    )?;
    host.set(
        "decode",
        Function::new(ctx.clone(), move |b: ArrayBuffer<'js>| {
            let b = bytes(&b);
            let b = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b);
            String::from_utf8_lossy(b).into_owned()
        })?,
    )?;
    host.set(
        "toBase64",
        Function::new(ctx.clone(), move |b: ArrayBuffer<'js>| {
            STANDARD.encode(bytes(&b))
        })?,
    )?;
    host.set(
        "fromBase64",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, s: String| -> rquickjs::Result<Value<'js>> {
                match STANDARD_NO_PAD.decode(s.trim_end_matches('=')) {
                    Ok(data) => Ok(ArrayBuffer::new(ctx, data)?.into_value()),
                    Err(_) => Ok(Value::new_null(ctx)),
                }
            },
        )?,
    )?;
    host.set(
        "url",
        Function::new(ctx.clone(), |href: String, base: String| {
            let parsed = if base.is_empty() {
                Url::parse(&href)
            } else {
                Url::parse(&base).and_then(|b| b.join(&href))
            };
            parsed.ok().map(|u| parts(&u))
        })?,
    )?;
    host.set(
        "urlSet",
        Function::new(ctx.clone(), |href: String, part: String, value: String| {
            set_part(&href, &part, &value).unwrap_or(href)
        })?,
    )?;
    Ok(host)
}

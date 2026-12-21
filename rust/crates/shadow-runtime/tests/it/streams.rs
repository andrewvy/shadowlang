//! Streamed answers in the runtime: `Response.stream` bodies (collected by `Router.handle`),
//! `Http.readStream` folding over parts, and the open answer let go however the fold ends.

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, EffectHandler, Error, Runtime, RuntimeOptions, Value};
use shadow_store::MemoryStore;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const SRC: &str = r#"
origin s.Site = "http://site.test"

fn s.count(n: Int): Unit / {Stream} {
  if n > 0 { Stream.write(Int.toText(n) ++ ","); s.count(n - 1) } else { () }
}
fn s.ticks(req: Request): Response { Response.stream(200, "text/plain", fn() => s.count(3)) }
fn s.events(req: Request): Response {
  Response.stream(200, "text/event-stream", fn() => { Stream.event("", "a"); Stream.event("end", "b\nc") })
}
fn s.router(): Router { Router.routes([Route.get("/ticks", s.ticks), Route.get("/events", s.events)]) }
fn s.handled(path: Text): Text / {Test} { Response.body(Router.handle(s.router(), Request.get(path))) }

fn s.size(): Result<Int, HttpFailure> / {Http<s.Site>} {
  Http.readStream(s.Site, Request.get("/x"), fn(r: Response) => Continue(Response.status(r)), fn(n: Int, p: Bytes) => Continue(n + Bytes.size(p)))
}
fn s.stopAtOnce(): Result<Int, HttpFailure> / {Http<s.Site>} {
  Http.readStream(s.Site, Request.get("/x"), fn(r: Response) => Stop(7), fn(n: Int, p: Bytes) => Continue(n + 1))
}
fn s.failInStep(): Result<Result<Int, HttpFailure>, Text> / {Http<s.Site>} {
  catch(fn() => Http.readStream(s.Site, Request.get("/x"), fn(r: Response) => Continue(0), fn(n: Int, p: Bytes) => Fail.fail("no")))
}
fn s.postRead(): Result<Int, HttpFailure> / {Http<s.Site>} {
  Http.readStream(s.Site, Request.post("/x"), fn(r: Response) => Continue(0), fn(n: Int, p: Bytes) => Continue(n))
}
fn s.outside(): Unit / {Stream} { Stream.write("x") }
"#;

/// The test handler, with the answers it opened and let go noted.
struct Noting {
    inner: TestHandler,
    log: Mutex<Vec<String>>,
}

impl EffectHandler for Noting {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if op == "Http.open" || op == "Http.close" {
            self.log.lock().unwrap().push(op.to_string());
        }
        self.inner.perform(op, args)
    }
}

fn run(name: &str) -> (Result<String, String>, Vec<String>) {
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (defs, ns): (Arc<dyn Defs>, HashMap<String, String>) = tokio.block_on(async {
        let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
        cb.init().await.unwrap();
        cb.edit("main", &EditRequest { source: Some(SRC.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() })
            .await
            .map_err(|e| format!("{}: {:?}", e.text, e.pos))
            .unwrap();
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        for h in ns.values() {
            cb.get_def(h).await.unwrap();
        }
        (FrozenDefs::of(&cb) as Arc<dyn Defs>, ns.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    });
    let h = Arc::new(Noting { inner: TestHandler::new(Some(defs.clone())), log: Mutex::new(vec![]) });
    let rt = Runtime::new(defs, RuntimeOptions { handler: h.clone(), granted: None, fuel: None });
    let (f, args) = match name.split_once(' ') {
        Some((f, a)) => (f, vec![Value::text(a)]),
        None => (name, vec![]),
    };
    let out = rt.call(&ns[f], args).map(|v| shadow_runtime::value::stringify(&shadow_runtime::to_json(&v))).map_err(|e| e.message());
    let log = std::mem::take(&mut *h.log.lock().unwrap());
    (out, log)
}

#[test]
fn a_streamed_body_runs_in_a_test_and_its_parts_make_the_body() {
    assert_eq!(run("s.handled /ticks").0.unwrap(), "\"3,2,1,\"");
    assert_eq!(run("s.handled /events").0.unwrap(), "\"data: a\\n\\nevent: end\\ndata: b\\ndata: c\\n\\n\"");
    let e = run("s.outside").0.unwrap_err();
    assert!(e.contains("Stream.write writes the body of a streamed answer"), "{e}");
}

#[test]
fn a_read_stream_folds_and_always_lets_its_answer_go() {
    // The test handler answers with what it would have sent, as one part.
    let (out, log) = run("s.size");
    let out = out.unwrap();
    let n: i64 = out.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(-1);
    assert!(out.contains("Ok") && n > 200, "status plus the size of the echo, got {out}");
    assert_eq!(log, ["Http.open", "Http.close"]);
    assert_eq!(run("s.stopAtOnce").1, ["Http.open", "Http.close"]);
    let (out, log) = run("s.failInStep");
    assert!(out.unwrap().contains("no"));
    assert_eq!(log, ["Http.open", "Http.close"], "closed when step fails");
    let e = run("s.postRead").0.unwrap_err();
    assert!(e.contains("Http.readStream sends GET or HEAD"), "{e}");
}

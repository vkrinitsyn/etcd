// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
use super::*;

fn g(key: &[u8], end: &[u8], perm: i16) -> Grant {
    Grant { key: key.to_vec(), range_end: end.to_vec(), perm }
}

#[test]
fn prefix_end_raises_the_last_byte() {
    assert_eq!(prefix_end(b"/a/t/"), b"/a/t0".to_vec());
    assert_eq!(prefix_end(b"a\xff"), b"b".to_vec());
    assert_eq!(prefix_end(b"\xff\xff"), vec![0], "no end: every key");
    assert_eq!(prefix_end(b""), vec![0], "the empty prefix: every key");
}

#[test]
fn a_prefix_grant_covers_its_keys_only() {
    let gs = [Grant::prefix(b"/a/t/g/", READ)];
    assert!(permits(&gs, b"/a/t/g/x", b"", READ));
    assert!(permits(&gs, b"/a/t/g/", &prefix_end(b"/a/t/g/"), READ), "the whole prefix as a range");
    assert!(!permits(&gs, b"/a/t/g/x", b"", WRITE), "read only");
    assert!(!permits(&gs, b"/a/t/d/x", b"", READ), "another prefix");
    assert!(!permits(&gs, b"/a/t/", &prefix_end(b"/a/t/"), READ), "a range wider than the grant");
    assert!(!permits(&gs, b"/a/u/g/x", b"", READ), "another tenant");
}

#[test]
fn readwrite_gives_both_and_either() {
    let gs = [Grant::prefix(b"/a/t/o/s/", READWRITE)];
    assert!(permits(&gs, b"/a/t/o/s/k", b"", READ));
    assert!(permits(&gs, b"/a/t/o/s/k", b"", WRITE));
    assert!(permits(&gs, b"/a/t/o/s/k", b"", READWRITE));
}

#[test]
fn a_read_and_a_write_grant_do_not_add_up_to_both() {
    let gs = [Grant::prefix(b"/p/", READ), Grant::prefix(b"/p/", WRITE)];
    assert!(permits(&gs, b"/p/k", b"", READ));
    assert!(permits(&gs, b"/p/k", b"", WRITE));
    assert!(!permits(&gs, b"/p/k", b"", READWRITE), "no single grant gives both");
}

#[test]
fn adjacent_grants_cover_a_range_across_both() {
    let gs = [g(b"a", b"m", READ), g(b"m", b"z", READ)];
    assert!(permits(&gs, b"c", b"x", READ));
    let gap = [g(b"a", b"k", READ), g(b"m", b"z", READ)];
    assert!(!permits(&gap, b"c", b"x", READ), "the gap k..m is not covered");
}

#[test]
fn an_open_grant_covers_every_key_after_it() {
    let gs = [g(b"m", &[0], READ)];
    assert!(permits(&gs, b"q", &[0], READ));
    assert!(permits(&gs, b"m", b"", READ));
    assert!(!permits(&gs, b"a", b"", READ));
}

#[test]
fn nothing_is_let_on_an_empty_range_or_a_bad_want() {
    let gs = [g(b"", &[0], READWRITE)];
    assert!(!permits(&gs, b"b", b"a", READ), "end before start");
    assert!(!permits(&gs, b"a", b"a", READ), "end at start");
    assert!(!permits(&gs, b"a", b"", 0), "want nothing");
    assert!(!permits(&gs, b"a", b"", 4), "want past READWRITE");
    assert!(!permits(&[], b"a", b"", READ), "no grants");
}

#[test]
fn a_grant_with_an_empty_interval_is_ignored() {
    let gs = [g(b"m", b"a", READ), g(b"a", b"z", READ)];
    assert!(permits(&gs, b"b", b"", READ));
    let only = [g(b"m", b"a", READ)];
    assert!(!permits(&only, b"m", b"", READ));
}

/// [identity] the request hook runs on every call before the service: a header the client sent
/// is taken away, the embedder's own put in its place
#[tokio::test]
async fn a_hooked_service_sees_the_header_the_embedder_set() {
    use tonic::codegen::Service;
    #[derive(Clone)]
    struct Echo;
    impl tonic::server::NamedService for Echo {
        const NAME: &'static str = "test.Echo";
    }
    impl Service<HttpRequest> for Echo {
        type Response = tonic::codegen::http::Response<tonic::body::Body>;
        type Error = std::convert::Infallible;
        type Future = std::future::Ready<Result<Self::Response, Self::Error>>;
        fn poll_ready(&mut self, _cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn call(&mut self, req: HttpRequest) -> Self::Future {
            let seen = req.headers().get("x-who").map(|v| v.to_str().unwrap_or("").to_string()).unwrap_or_default();
            let mut r = tonic::codegen::http::Response::new(tonic::body::Body::empty());
            r.headers_mut().insert("x-seen", seen.parse().unwrap());
            std::future::ready(Ok(r))
        }
    }
    let hook: RequestHook = Arc::new(|req: &mut HttpRequest| {
        req.headers_mut().remove("x-who");
        req.headers_mut().insert("x-who", "cert-uuid".parse().unwrap());
    });
    assert_eq!(<Hooked<Echo> as tonic::server::NamedService>::NAME, "test.Echo");
    let mut s = Hooked::new(Echo, hook);
    let mut req = HttpRequest::new(tonic::body::Body::empty());
    req.headers_mut().insert("x-who", "what-the-client-said".parse().unwrap());
    let r = s.call(req).await.unwrap();
    assert_eq!(r.headers().get("x-seen").unwrap(), "cert-uuid");
}

#[cfg(not(unix))]
use self::setup_local as setup;
use super::protocol::{PublishProtocol, RequestProtocol};
#[cfg(unix)]
use crate::protocol::KEEP_ALIVE_TIMEOUT_S;
use crate::{
    client::Client,
    err::{BusError, BusResult},
    prelude::ServerBuilder,
    protocol::REQUEST_TIMEOUT_S,
    stopper::Stopper,
    topic::{Path, Topic},
};
use futures::{stream::FuturesUnordered, StreamExt};
use std::time::{Duration, Instant};
#[cfg(unix)]
use tokio::{io::AsyncWriteExt, net::UnixStream};
use tokio::{join, task::JoinHandle};

#[derive(Clone, Deserialize, Serialize, PartialEq, Debug)]
struct TestPub(pub String);

impl PublishProtocol for TestPub {
    fn prefix() -> &'static str {
        "test"
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Debug)]
struct TestReq(pub String);

#[derive(Clone, Deserialize, Serialize, PartialEq, Debug)]
struct TestRsp(pub String);

impl RequestProtocol for TestReq {
    type Rsp = TestRsp;
    fn prefix() -> &'static str {
        "test"
    }
}

fn p(path: &str) -> Path {
    path.parse().unwrap()
}

fn t(topic: &str) -> Topic {
    topic.parse().unwrap()
}

#[cfg(unix)]
pub(crate) fn unique_addr() -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/tmp/{}", uuid::Uuid::new_v4()))
}

#[cfg(unix)]
async fn setup() -> (Client, Client, impl Stopper) {
    let addr = unique_addr();
    let stopper = crate::transport::unix::serve(&addr).unwrap();

    let client_1 = crate::transport::unix::connect(&addr).await.unwrap();
    let client_2 = crate::transport::unix::connect(&addr).await.unwrap();

    (client_1, client_2, stopper)
}

async fn setup_tcp() -> (Client, Client, impl Stopper) {
    let addr = "127.0.0.1:8999";
    let stopper = crate::transport::tcp::serve(addr).await.unwrap();

    let client_1 = crate::transport::tcp::connect(addr).await.unwrap();
    let client_2 = crate::transport::tcp::connect(addr).await.unwrap();

    (client_1, client_2, stopper)
}

async fn setup_local() -> (Client, Client, impl Stopper) {
    let (stopper, connector) = crate::transport::memory::serve().unwrap();

    let client_1 = crate::transport::memory::connect(&connector).unwrap();
    let client_2 = crate::transport::memory::connect(&connector).unwrap();

    (client_1, client_2, stopper)
}

#[tokio::test]
async fn test_tcp() {
    let (client_1, client_2, stopper) = setup_tcp().await;

    let mut rx = client_1.subscribe::<TestPub>(p("a/b/c")).await.unwrap();

    client_2
        .publish(p("a/b/c"), &TestPub("d".into()))
        .await
        .unwrap();
    let (topic, payload) = rx.recv().await.unwrap();

    assert_eq!("a/b/c", topic.as_str());
    assert_eq!(&"d", &payload.0);

    stopper.stop().await.unwrap();
}

#[tokio::test]
async fn test_subscribe_publish_local() {
    let (client_1, client_2, stopper) = setup_local().await;

    let mut rx = client_1.subscribe::<TestPub>(p("a/b/c")).await.unwrap();

    client_2
        .publish(p("a/b/c"), &TestPub("d".into()))
        .await
        .unwrap();
    let (topic, payload) = rx.recv().await.unwrap();

    assert_eq!("a/b/c", topic.as_str());
    assert_eq!(&"d", &payload.0);

    stopper.stop().await.expect_err("Expect channel closed");
}

#[tokio::test]
async fn test_subscribe_publish() {
    let (client_1, client_2, _stopper) = setup().await;

    let mut rx = client_1.subscribe::<TestPub>(p("a/b/c")).await.unwrap();

    client_2
        .publish(p("a/b/c"), &TestPub("d".into()))
        .await
        .unwrap();
    let (topic, payload) = rx.recv().await.unwrap();

    assert_eq!("a/b/c", topic.as_str());
    assert_eq!("d", payload.0);
}

#[tokio::test]
async fn test_subscribe_publish_empty_topic() {
    let (client_1, client_2, _stopper) = setup().await;

    let mut rx = client_1.subscribe::<TestPub>(p("")).await.unwrap();

    client_2.publish(p(""), &TestPub("d".into())).await.unwrap();
    let (topic, payload) = rx.recv().await.unwrap();

    assert!(topic.is_root());
    assert_eq!("d", payload.0);
}

#[tokio::test]
async fn test_subscription_stream() {
    let (client_1, client_2, stopper) = setup_local().await;

    let mut subscription = client_1.subscribe::<TestPub>(p("a/b/c")).await.unwrap();

    client_2
        .publish(p("a/b/c"), &TestPub("d".into()))
        .await
        .unwrap();

    let (topic, payload) = subscription.next().await.unwrap();

    assert_eq!("a/b/c", topic.as_str());
    assert_eq!("d", payload.0);

    stopper.stop().await.expect_err("Expect channel closed");
}

#[tokio::test]
async fn test_unsubscribe() {
    let (client_1, client_2, _stopper) = setup().await;

    {
        let _subscription = client_1.subscribe::<TestPub>(p("a/b/c")).await.unwrap();
        // receiver goes out of scope - unsubscribe
    }

    // new subscription to the topic
    let mut subscription_2 = client_1.subscribe::<TestPub>(p("a/b/c")).await.unwrap();

    // client receives new value on topic
    client_2
        .publish(p("a/b/c"), &TestPub("e".into()))
        .await
        .unwrap();

    // callback is called with correct value
    let (topic, payload) = subscription_2.recv().await.unwrap();
    assert_eq!("a/b/c", topic.as_str());
    assert_eq!("e", payload.0);
}

#[tokio::test]
async fn test_unsubscribe_2() {
    let (client_1, client_2, _stopper) = setup().await;

    {
        let _ = client_1.subscribe::<TestPub>(p("a/b/c")).await.unwrap();
        // receiver goes out of scope - unsubscribe
    }

    // new subscription to the topic
    let mut rx = client_1.subscribe::<TestPub>(p("a/b/c")).await.unwrap();

    // client receives message on unsubscribed topic
    // cleanup of old subscription
    client_2
        .publish(p("a/b/c"), &TestPub("d".into()))
        .await
        .unwrap();

    // callback of new subscription is called with correct value
    let (topic, payload) = rx.recv().await.unwrap();
    assert_eq!("a/b/c", topic.as_str());
    assert_eq!("d", payload.0);
}

#[tokio::test]
async fn test_request_response() {
    let (client_1, client_2, _stopper) = setup().await;

    let mut rx = client_1.serve::<TestReq>(p("ping")).await.unwrap();

    let ping_task = tokio::spawn(async move {
        let (topic, req_id, req) = rx.recv().await.unwrap();

        assert_eq!("ping", topic.as_str());
        assert_eq!("PING", req.0);

        client_1
            .respond::<TestReq>(req_id, &TestRsp("PONG".into()))
            .await
            .unwrap();
    });

    let rsp_payload = client_2
        .request(p("ping"), &TestReq("PING".into()))
        .await
        .unwrap();

    assert_eq!("PONG", rsp_payload.0);

    let _ = tokio::try_join!(ping_task).unwrap();
}

#[tokio::test]
async fn server_survives_timeout_of_answered_request() {
    let (client_1, client_2, _stopper) = setup_local().await;

    let mut rx = client_1.serve::<TestReq>(p("ping")).await.unwrap();
    tokio::spawn(async move {
        while let Some((_, req_id, _)) = rx.recv().await {
            client_1
                .respond::<TestReq>(req_id, &TestRsp("PONG".into()))
                .await
                .unwrap();
        }
    });

    client_2
        .request(p("ping"), &TestReq("PING".into()))
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_secs(REQUEST_TIMEOUT_S + 1)).await;

    let rsp = client_2
        .request(p("ping"), &TestReq("PING".into()))
        .await
        .unwrap();
    assert_eq!("PONG", rsp.0);
}

#[tokio::test]
async fn test_request_subscription_stream() {
    let (client_1, client_2, stopper) = setup_local().await;

    let mut request_subscription = client_1.serve::<TestReq>(p("ping")).await.unwrap();

    let ping_task = tokio::spawn(async move {
        let (topic, req_id, req) = request_subscription.next().await.unwrap();

        assert_eq!("ping", topic.as_str());
        assert_eq!("PING", req.0);

        client_1
            .respond::<TestReq>(req_id, &TestRsp("PONG".into()))
            .await
            .unwrap();
    });

    let rsp_payload = client_2
        .request(p("ping"), &TestReq("PING".into()))
        .await
        .unwrap();

    assert_eq!("PONG", rsp_payload.0);

    let _ = tokio::try_join!(ping_task).unwrap();

    stopper.stop().await.expect_err("Expect channel closed");
}

#[tokio::test]
async fn test_unserve() {
    let (client_1, client_2, _stopper) = setup().await;

    {
        let _request_subscription = client_2.serve::<TestReq>(p("ping")).await.unwrap();
        // request subscription goes out of scope, client stops serving the topic
    }

    // now another client can serve the topic
    let mut request_subscription = client_1.serve::<TestReq>(p("ping")).await.unwrap();

    let ping_task = tokio::spawn(async move {
        let (topic, req_id, req) = request_subscription.recv().await.unwrap();

        assert_eq!("ping", topic.as_str());
        assert_eq!("PING", req.0);

        client_1
            .respond::<TestReq>(req_id, &TestRsp("PONG".into()))
            .await
            .unwrap();
    });

    let rsp_payload = client_2
        .request(p("ping"), &TestReq("PING".into()))
        .await
        .unwrap();

    assert_eq!("PONG", rsp_payload.0);

    let _ = tokio::try_join!(ping_task).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn stress_test_pub_sub() {
    let start = Instant::now();

    // let mut core = Core::new();
    let listener = crate::transport::unix::UnixListener::new(&".test".into()).unwrap();
    let stopper = crate::server::listen::listen_and_serve(listener).unwrap();
    // let _core_join_handle = core.spawn().unwrap();

    let mut client_join_handles = FuturesUnordered::new();

    async fn run_client(client_id: i32) -> BusResult<i32> {
        let topic = Path::root();

        let client = crate::transport::unix::connect(&".test".into()).await?;
        let mut sub = client.subscribe::<TestPub>(topic).await?;

        let a: JoinHandle<BusResult<()>> = tokio::spawn(async move {
            let topic = Path::root();
            for msg_id in 0..1u32 {
                let msg = &TestPub(format!("{}:{}", client_id, msg_id));
                client.publish(topic.clone(), msg).await?;
            }
            Ok(())
        });

        let b: JoinHandle<BusResult<()>> = tokio::spawn(async move {
            for _ in 0..100u32 {
                sub.recv().await.unwrap();
            }
            Ok(())
        });

        let c = join!(a, b);

        c.0??;
        c.1??;

        Ok(client_id)
    }

    for client_id in 0..100 {
        client_join_handles.push(run_client(client_id));
    }

    while let Some(result) = client_join_handles.next().await {
        result.unwrap();
    }

    let end = Instant::now();
    let duration = end - start;

    stopper.stop().await.unwrap();

    println!("{}", duration.as_millis());
}

#[tokio::test]
async fn stress_test_pub_sub_memory() {
    let start = Instant::now();

    let (stopper, connector) = crate::transport::memory::serve().unwrap();

    let mut client_join_handles = FuturesUnordered::new();

    async fn run_client(client_id: i32, client: Client) -> BusResult<()> {
        let topic = Path::root();
        let mut sub = client.subscribe::<TestPub>(topic).await?;

        let a: JoinHandle<BusResult<()>> = tokio::spawn(async move {
            let topic = Path::root();
            for msg_id in 0..100u32 {
                let msg = &TestPub(format!("{}:{}", client_id, msg_id));
                client.publish(topic.clone(), msg).await?;
            }
            Ok(())
        });

        let b: JoinHandle<BusResult<()>> = tokio::spawn(async move {
            for _ in 0..100u32 {
                sub.recv().await.unwrap();
            }
            Ok(())
        });

        let c = join!(a, b);

        c.0??;
        c.1??;

        Ok(())
    }

    for client_id in 0..100 {
        let client = crate::transport::memory::connect(&connector).unwrap();
        client_join_handles.push(run_client(client_id, client));
    }

    while let Some(result) = client_join_handles.next().await {
        result.unwrap();
    }

    let end = Instant::now();
    let duration = end - start;

    println!("{}", duration.as_millis());

    stopper.stop().await.unwrap();
}

#[tokio::test]
async fn test_compression() {
    let sent = vec![42u8; 10000];
    let (client_1, client_2, _stopper) = setup().await;

    let mut sub = client_2.subscribe_bytes(t("topic:")).await.unwrap();
    client_1.publish_bytes(t("topic:"), sent).await.unwrap();

    let received: Vec<u8> = sub.recv().await.unwrap().payload.into();
    assert_eq!(received.len(), 10000);
    for byte in received {
        assert_eq!(byte, 42u8);
    }
}

#[tokio::test]
async fn test_respond_with_bad_request_id() {
    let (client_1, client_2, _stopper) = setup().await;

    let mut rx = client_1.serve::<TestReq>(p("ping")).await.unwrap();

    let ping_task = tokio::spawn(async move {
        let (topic, req_id, req) = rx.recv().await.unwrap();

        assert_eq!("ping", topic.as_str());
        assert_eq!("PING", req.0);

        let result = client_1
            .respond::<TestReq>(req_id + 1, &TestRsp("PONG".into()))
            .await;

        assert_eq!(
            BusResult::Err(BusError::RequestFailed(
                "Respond failed: Invalid request ID or requester disconnected".into()
            )),
            result
        );
    });

    let _ = tokio::time::timeout(
        Duration::from_secs(3),
        client_2.request(p("ping"), &TestReq("PING".into())),
    )
    .await;

    let _ = tokio::try_join!(ping_task).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn malformed_message_does_not_crash_server() {
    let addr = unique_addr();
    let (stopper, _) = ServerBuilder::new()
        .serve_unix_socket(addr.clone())
        .build()
        .await
        .unwrap();
    let mut socket = UnixStream::connect(addr.clone()).await.unwrap();
    let _ = socket.write(&[0, 0, 0, 1, 0]).await.unwrap();

    let c1 = crate::transport::unix::connect(&addr).await.unwrap();

    let mut socket = UnixStream::connect(addr.clone()).await.unwrap();
    let _ = socket.write(&[0, 0, 0, 1, 0]).await.unwrap();

    let c2 = crate::transport::unix::connect(&addr).await.unwrap();

    let mut socket = UnixStream::connect(addr.clone()).await.unwrap();
    let _ = socket.write(&[0, 0, 0, 1, 0]).await.unwrap();

    let mut sub = c1.subscribe::<TestPub>(p("a")).await.unwrap();

    let mut socket = UnixStream::connect(addr.clone()).await.unwrap();
    let _ = socket.write(&[0, 0, 0, 1, 0]).await.unwrap();

    c2.publish(p("a"), &TestPub("hello".into())).await.unwrap();

    let mut socket = UnixStream::connect(addr.clone()).await.unwrap();
    let _ = socket.write(&[0, 0, 0, 1, 0]).await.unwrap();

    assert_eq!(sub.recv().await.unwrap(), (p("a"), TestPub("hello".into())));

    let mut socket = UnixStream::connect(addr.clone()).await.unwrap();
    let _ = socket.write(&[0, 0, 0, 1, 0]).await.unwrap();

    stopper.stop().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn test_multi_transport() {
    let unix_addr = crate::test::unique_addr();
    let tcp_addr = "127.0.0.1:8445";

    let (stopper, memory_connector) = ServerBuilder::new()
        .serve_memory()
        .serve_unix_socket(unix_addr.clone())
        .serve_tcp(tcp_addr.parse().unwrap())
        .build()
        .await
        .unwrap();

    let memory_client = memory_connector.unwrap().connect().await.unwrap();
    let unix_client = crate::transport::unix::connect(&unix_addr).await.unwrap();
    let tcp_client = crate::transport::tcp::connect(tcp_addr).await.unwrap();

    let mut memory_client_sub = memory_client.subscribe::<TestPub>(p("*")).await.unwrap();
    let mut unix_client_sub = unix_client.subscribe::<TestPub>(p("*")).await.unwrap();
    let mut tcp_client_sub = tcp_client.subscribe::<TestPub>(p("*")).await.unwrap();

    let memory_client_test_msg = TestPub("m".into());
    memory_client
        .publish(p("m"), &memory_client_test_msg)
        .await
        .unwrap();
    assert_eq!(
        memory_client_test_msg,
        memory_client_sub.recv().await.unwrap().1
    );
    assert_eq!(
        memory_client_test_msg,
        unix_client_sub.recv().await.unwrap().1
    );
    assert_eq!(
        memory_client_test_msg,
        tcp_client_sub.recv().await.unwrap().1
    );

    let unix_client_test_msg = TestPub("u".into());
    unix_client
        .publish(p("u"), &unix_client_test_msg)
        .await
        .unwrap();
    assert_eq!(
        unix_client_test_msg,
        memory_client_sub.recv().await.unwrap().1
    );
    assert_eq!(
        unix_client_test_msg,
        unix_client_sub.recv().await.unwrap().1
    );
    assert_eq!(unix_client_test_msg, tcp_client_sub.recv().await.unwrap().1);

    let tcp_client_test_msg = TestPub("t".into());
    tcp_client
        .publish(p("t"), &tcp_client_test_msg)
        .await
        .unwrap();
    assert_eq!(
        tcp_client_test_msg,
        memory_client_sub.recv().await.unwrap().1
    );
    assert_eq!(tcp_client_test_msg, unix_client_sub.recv().await.unwrap().1);
    assert_eq!(tcp_client_test_msg, tcp_client_sub.recv().await.unwrap().1);

    assert_eq!(Err(BusError::ChannelClosed), stopper.stop().await);
}

#[cfg(unix)]
#[tokio::test]
pub async fn test_client_timeout() {
    let addr = unique_addr();
    let (stopper, _) = ServerBuilder::new()
        .serve_unix_socket(addr.clone())
        .build()
        .await
        .unwrap();
    let socket = UnixStream::connect(addr.clone()).await.unwrap();

    tokio::time::sleep(Duration::from_secs(KEEP_ALIVE_TIMEOUT_S + 1)).await;

    // The connection has been closed by the server, write fails.
    assert!(matches!(socket.try_write(&[0x00]), Err(_)));

    stopper.stop().await.unwrap();
}

#[tokio::test]
pub async fn test_dropping_server_stopper_stops_server() {
    let (stopper, connector) = ServerBuilder::new().serve_memory().build().await.unwrap();

    let client = connector.unwrap().connect().await.unwrap();

    let publish_result = client.publish(p("test"), &TestPub("Test".into())).await;

    assert!(matches!(publish_result, Ok(_)));

    drop(stopper);

    let publish_result = client.publish(p("test"), &TestPub("Test".into())).await;

    assert!(matches!(
        publish_result,
        Err(BusError::RequestFailedChannelClosed)
    ));
}

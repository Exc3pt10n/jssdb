//! Topics of Apache Kafka, and of brokers that speak its protocol. The broker is only asked for
//! messages: how far a table has read is stored with the table and not there.

use crate::connect::{Access, Trust};
use crate::stream::{Message, Parts, Positions, Read, Stream};
use krafka::auth::{AuthConfig, TlsConfig};
use krafka::consumer::{AutoOffsetReset, IsolationLevel};
use krafka::{Kafka as Client, KrafkaError};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

pub const PREFIX: &str = "kafka://";
pub const EXAMPLE: &str = "kafka://NUTZER@SERVER:9092";

/// The entry of the positions that says which topic they belong to. One that was deleted and
/// created again has the same name and another one of these.
const TOPIC: &str = "kennung";

/// So long a broker may say nothing at all.
const PATIENCE: Duration = Duration::from_secs(30);

pub struct Kafka {
    client: Client,
    run: Runtime,
}

fn sasl(p: &Parts, password: Option<&String>) -> Result<Option<AuthConfig>, String> {
    let mut how = "plain";
    for (key, value) in &p.options {
        match (*key, *value) {
            ("sasl", v @ ("plain" | "scram-sha-256" | "scram-sha-512")) => how = v,
            _ => return Err(format!("'{key}={value}' geht in der Adresse nicht. Möglich ist sasl=plain, sasl=scram-sha-256 oder sasl=scram-sha-512")),
        }
    }
    let Some(user) = p.user else {
        return if p.options.is_empty() { Ok(None) } else { Err("mit 'sasl' gehört ein Nutzer in die Adresse".into()) };
    };
    let password = password.map_or("", String::as_str);
    Ok(Some(match how {
        "scram-sha-256" => AuthConfig::sasl_scram_sha256(user, password),
        "scram-sha-512" => AuthConfig::sasl_scram_sha512(user, password),
        _ => AuthConfig::sasl_plain(user, password),
    }))
}

pub fn check_address(address: &str) -> Result<(), String> {
    Parts::read(address, PREFIX, EXAMPLE).and_then(|p| sasl(&p, None)).map(|_| ())
}

fn message(e: &KrafkaError) -> String {
    let mut text = match e {
        KrafkaError::Network(_) | KrafkaError::Timeout { .. } => format!("der Broker ist nicht erreichbar: {e}"),
        KrafkaError::Auth { .. } => format!("die Anmeldung am Broker geht nicht: {e}"),
        _ => format!("der Broker meldet: {e}"),
    };
    let mut next = std::error::Error::source(e);
    while let Some(s) = next {
        if !text.contains(&s.to_string()) {
            text = format!("{text}: {s}");
        }
        next = s.source();
    }
    text
}

impl Kafka {
    pub fn connect(a: &Access) -> Result<Kafka, String> {
        let p = Parts::read(&a.address, PREFIX, EXAMPLE)?;
        let mut auth = sasl(&p, a.password.as_ref())?.unwrap_or_else(AuthConfig::plaintext);
        if p.encrypted(&a.trust) {
            let tls = match &a.trust {
                Trust::Authority(pem) => TlsConfig::new().with_ca_cert_pem(pem.as_bytes()),
                _ => TlsConfig::new().with_native_roots(),
            };
            auth = auth.with_tls(tls);
        }
        let run = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().map_err(|e| e.to_string())?;
        let client = Client::builder(p.servers.join(","))
            .client_id("jssdb")
            .security(auth)
            .connect_timeout(Duration::from_secs(15))
            .request_timeout(PATIENCE)
            // Asking for a topic that does not exist must not create it.
            .allow_auto_create_topics(false);
        let client = run.block_on(client.connect()).map_err(|e| message(&e))?;
        Ok(Kafka { client, run })
    }
}

async fn read(client: &Client, topic: &str, from: &Positions, most: usize) -> Result<Read, String> {
    let failed = |e: KrafkaError| message(&e);
    let consumer = client
        .consumer_without_group()
        .auto_offset_reset(AutoOffsetReset::Earliest)
        .enable_auto_commit(false)
        // What a transaction took back never happened.
        .isolation_level(IsolationLevel::ReadCommitted)
        .max_poll_records(10_000)
        .fetch_max_wait(Duration::from_millis(100))
        .build().await.map_err(failed)?;
    let found = consumer.fetch_metadata(Some(topic)).await.ok().and_then(|m| m.topics.into_iter().next());
    let info = found.filter(|t| t.partition_count() > 0).ok_or_else(|| format!("das Thema '{topic}' gibt es dort nicht, oder der Nutzer darf es nicht lesen"))?;
    let mut out = Read { positions: from.clone(), ..Read::default() };
    // Brokers before version 2.8 have none.
    let id: String = info.topic_id.iter().map(|b| format!("{b:02x}")).collect();
    if let Some(old) = out.positions.insert(TOPIC.into(), id.clone())
        && old != id
    {
        out.warnings.push(format!("das Thema '{topic}' wurde neu angelegt und wird von vorn gelesen. Was schon in der Tabelle steht, bleibt"));
        out.positions.retain(|part, _| part == TOPIC);
    }
    let mut partitions: Vec<_> = info.partitions.keys().copied().collect();
    partitions.sort_unstable();
    consumer.assign(topic, partitions.clone()).await.map_err(failed)?;
    // Each partition with the place up to which this looks. Who writes all the time must not keep it busy forever.
    let mut open = Vec::new();
    for p in &partitions {
        let (first, end) = consumer.fetch_watermarks(topic, *p).await.map_err(failed)?;
        let mut at = out.positions.get(&p.to_string()).and_then(|o| o.parse().ok());
        if let Some(old) = at.filter(|at| *at < first) {
            out.warnings.push(format!("der Broker hat in Partition {p} bis zu {} Nachrichten gelöscht, bevor sie gelesen wurden", first - old));
            at = Some(first);
        }
        if let Some(old) = at.filter(|at| *at > end) {
            out.warnings.push(format!("dem Broker fehlen in Partition {p} {} Nachrichten, die schon gelesen sind. Weiter geht es mit neuen", old - end));
            at = Some(end);
        }
        let at = at.unwrap_or(first);
        consumer.seek(topic, *p, at).await.map_err(failed)?;
        out.positions.insert(p.to_string(), at.to_string());
        if at < end {
            open.push((*p, end));
        } else {
            consumer.pause(topic, &[*p]).await;
        }
    }
    let mut heard = Instant::now();
    while !open.is_empty() && out.messages.len() < most {
        let records = consumer.poll(Duration::from_millis(500)).await.map_err(failed)?;
        for r in &records {
            out.messages.push(Message {
                topic: topic.into(),
                place: format!("Partition {}, Position {}", r.partition, r.offset),
                time: (r.timestamp >= 0).then(|| r.timestamp.saturating_mul(1000)),
                key: r.key.as_ref().map(|k| k.to_vec()),
                content: r.value.as_ref().map(|v| v.to_vec()),
            });
        }
        // Not every place holds a message: some were replaced by later ones or belong to transactions.
        let mut done = Vec::new();
        for (p, end) in &open {
            let Some(at) = consumer.position(topic, *p).await else { continue };
            let text = at.to_string();
            if out.positions.insert(p.to_string(), text.clone()).is_none_or(|old| old != text) {
                heard = Instant::now();
            }
            if at >= *end {
                done.push(*p);
            }
        }
        if !done.is_empty() {
            consumer.pause(topic, &done).await;
            open.retain(|(p, _)| !done.contains(p));
        }
        if heard.elapsed() > PATIENCE {
            return Err(format!("der Broker liefert aus '{topic}' seit {} Sekunden nichts mehr, obwohl noch Nachrichten da sind", PATIENCE.as_secs()));
        }
    }
    out.more = !open.is_empty();
    let _ = consumer.close().await;
    Ok(out)
}

impl Stream for Kafka {
    fn check(&mut self) -> Result<String, String> {
        Ok(format!("{} Themen sind da", self.topics()?.len()))
    }

    fn sample(&mut self, _: &str, topic: &str, most: usize) -> Result<Vec<Message>, String> {
        Ok(self.read("", topic, &Positions::new(), most)?.messages)
    }

    fn topics(&mut self) -> Result<Vec<(String, Option<u64>)>, String> {
        self.run.block_on(async {
            let names = self.client.admin().list_topics(Default::default()).await.map_err(|e| message(&e))?;
            let consumer = self.client.consumer_without_group().build().await.map_err(|e| message(&e))?;
            let mut out = Vec::new();
            for name in names {
                let mut count = Some(0);
                let info = consumer.fetch_metadata(Some(&name)).await.ok().and_then(|m| m.topics.into_iter().next());
                for p in info.iter().flat_map(|i| i.partitions.keys()) {
                    let marks = consumer.fetch_watermarks(&name, *p).await;
                    count = count.zip(marks.ok()).map(|(n, (first, end))| n + (end - first).max(0) as u64);
                }
                out.push((name, count.filter(|_| info.is_some())));
            }
            let _ = consumer.close().await;
            out.sort();
            Ok(out)
        })
    }

    fn read(&mut self, _: &str, topic: &str, from: &Positions, most: usize) -> Result<Read, String> {
        self.run.block_on(read(&self.client, topic, from, most))
    }
}

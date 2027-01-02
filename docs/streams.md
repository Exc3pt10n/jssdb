# Streams as sources

`Rohdaten` of the [platform](platform.md) can come from messages instead of files or a database: from a topic of Kafka, or from topics of MQTT, which machines, sensors and home automation speak. While the platform runs, tables and open pages follow within seconds.

```
jssdb app quelle    werk leitstand kafka://leser@broker.firma.de:9093      set up, asks for the password
jssdb app quelle    werk halle     mqtt://leser@broker.firma.de:8883
jssdb app quelle    werk leitstand                                         list the topics
jssdb app vorschlag werk messwerte --quelle leitstand                      propose a model for one of them
```

As with [databases](platform.md#databases-as-sources), the model only names the source. Address and password are in `zugang/quellen.yaml` on each computer. If the broker asks for no user, leave the password empty.

## A table of messages

```yaml
tabelle: messwerte_roh
art: rohdaten
quelle: halle
thema: "halle/+/messwert"        # Kafka: the name of one topic. MQTT: + is one level, # all that follow
zeilen_aus: werte                # optional: each entry of this list in the message is a row
felder:
  nummer: {typ: ganzzahl, aus_nachricht: nummer}
  maschine: {typ: text, aus_nachricht: thema/2}
  zeit: {typ: zeitpunkt, spalte: kopf.zeit}
  sensor: text                   # from the entry of the list or, if it is not there, from the message
  wert: dezimal(12,3)
```

**Messages are JSON.** `spalte` is the path to a value, with dots between the names and with places in lists counted from 0, such as `kopf.zeit` or `werte.0.wert`. Without `spalte` it is the name of the field. A message that is a list has a row for each entry. A path that leads nowhere gives an empty value; if none of the fields is there, the message counts as wrong. Lists and objects can be stored as `text`. A `zeitpunkt` may be written as in ISO 8601, which is converted to UTC, as `20260102103000`, or as seconds, milliseconds or microseconds since 1970.

**`aus_nachricht`** takes something about the message instead:

| Value | Meaning |
|---|---|
| `nummer` | a running number of the rows, in the order in which they came |
| `zeit` | Kafka: the time that the message carries. MQTT has none, so it is the time of arrival. In UTC |
| `thema`, `thema/2` | the topic, or its second level |
| `schluessel` | the key; only Kafka has one |
| `inhalt` | the whole content as it is, for messages that are no JSON, such as a value alone |

**Wrong messages** are set aside like [wrong lines of a file](platform.md#what-a-run-does) and go to `plattform_fehler`, with the partition and position or the topic. Unlike with files that is the default, because nobody can take a message back, and one wrong message would stop all runs from then on. `falsche_zeilen: abbrechen` stops them nevertheless.

**Only the latest state** of each order or device: build a `bestand` from it that says with `reihenfolge: nummer` what came last. See [changes instead of rows](platform.md#changes-instead-of-rows). In Kafka a message with a key but without content usually means that what the key names is gone:

```sql
SELECT auftrag, menge, nummer, inhalt IS NULL AS weg FROM auftrag_roh   -- with geloescht: weg
```

The order of arrival decides, also for a message that comes late with an older time in it. So a table that reads a stream takes only the field with `aus_nachricht: nummer` as `reihenfolge`.

Order is only certain within one partition in Kafka and within one topic in MQTT.

## When messages are read

Each run takes what is there and does not wait for more. In [`zeitplan.yaml`](platform.md#schedule), `alle_sekunden: 5` looks every five seconds and computes only what follows from the new messages. A run takes up to 500,000 messages of a table; if there are more, it says so and the next one goes on.

What is stored stays. The platform never reads a stream anew, not even with `--neu`, because the broker may have deleted old messages by then. So a new column is empty in older rows, and removing or changing one is refused once there are rows. Give the table a new name to begin anew; that reads all that a Kafka topic still has. The `rohdaten` grow with each message; nothing is deleted by itself.

If a source does not answer, the run fails as it does with a database, and nothing of it is stored. The next one tries again.

## What happens after a crash

**Kafka: each message counts exactly once.** How far a table has read is stored in the table `plattform_positionen` in the same step as its rows, not at the broker. After a crash both are as they were before, and the next run goes on from there. Messages of transactions that were taken back are skipped. A run warns if the broker deleted messages before they were read, and if the topic was created anew. Choose the time for which Kafka keeps messages longer than the platform may stand still.

**MQTT depends on the sender and the broker,** because a broker forgets a message as soon as it is confirmed. The platform writes each one to its disk first and confirms it afterwards. From there it gets into the tables exactly once, as with Kafka. Before that:

| Sent with | What is certain |
|---|---|
| QoS 2 | exactly once |
| QoS 1 | nothing is lost, but a message can come twice after an interruption |
| QoS 0 | lost if the connection is interrupted just then or the platform does not run; some brokers keep even these |

- **The broker keeps what comes while the platform stands still,** within its own limits. Mosquitto keeps 1,000 messages for each client unless `max_queued_messages` says otherwise, drops further ones without telling anybody, and needs `persistence true` to have them after its own restart.
- **If the broker has forgotten the platform,** the run warns that messages may be missing.
- **Values that the broker keeps** (retained) come once, when a table is new. They come again if the broker has forgotten the platform.
- **Received messages wait** in `zugang/empfang` until a run has stored them. That folder is neither in Git nor in backups, and a copy of the project listens under a name of its own.
- While `starten` runs, it listens all the time. `ausfuehren` by itself connects, takes what the broker has kept, and leaves again.
- When a table is taken out of the model, the broker goes on keeping messages for it until its own time limit for clients that do not return (`persistent_client_expiration` in Mosquitto). Set one.

## Addresses

- **Encryption** is on unless the broker is on the same computer. `--ca DATEI` trusts the certificates of your own authority; `--unverschluesselt` allows a connection that others in the network can read, with the password in it.
- **Kafka:** several servers with commas between them. With a user, the way to sign in is `plain` unless the address ends in `?sasl=scram-sha-256` or `?sasl=scram-sha-512`. Not possible: certificates of clients, Kerberos, OAuth, Avro and Protobuf with a schema registry.
- **MQTT:** version 3.1.1, one server, directly over TCP. Not possible: version 5 alone, WebSockets, certificates of clients. `jssdb app quelle` lists the topics on which something came within five seconds, `vorschlag` listens for ten. What comes then is kept for the new table and loaded by the first run, with all that the broker collects until then. If the proposal fails, they are kept for a week for another try with the same table name. If you do not want the proposed table after all, the broker goes on collecting until its time limit.
- Some brokers do not refuse a topic that the user may not read, but stay silent.

**Home automation.** ioBroker, for example, can send its states to a broker or be one itself, each value alone in a topic of its own. `vorschlag` recognizes that and proposes a table with `thema`, `wert` and `zeit`. This was tried with such messages, not with ioBroker itself.

## What was tried

In the cloud, on 2026-12-31, by hand, besides the automatic tests:

- **Kafka 4.1.1 and 3.7.2:** compression with zstd, lz4 and snappy, encryption, signing in with each of the three ways, deleted messages, and a broker that stops answering. 423,000 messages came during 24 hard interruptions of the platform: none was missing and none was there twice.
- **Mosquitto 2.1.4:** encryption, signing in, a restart and a hard end of the broker. 126,240 messages with QoS 2 came during 20 hard interruptions: none was missing and none was there twice. With QoS 1, 79,740 messages and 14 interruptions left one of them twice.
- **Speed:** 1 million messages of 80 bytes from Kafka were stored after 2.9 seconds, in two runs of 0.5 million, with 0.3 GB of memory. 100 new ones into that table with one computed from it took 0.2 seconds (4 cores, the broker on the same computer).
- **Not tried:** other brokers, such as Redpanda, HiveMQ, EMQX or those of cloud providers, and clusters of several brokers.

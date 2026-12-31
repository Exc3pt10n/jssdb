# Changes from SAP systems

How the [platform](platform.md) gets data from SAP systems so that each run reads only what has changed. **None of this has been tried with a real SAP system.** It was built from public descriptions and tested against a stand-in.

## What is allowed

As of 31 December 2026, from public sources. This is no legal advice; ask SAP or your account manager before you use it.

| Way | State |
|---|---|
| ODP over RFC (the interface that many tools used for delta loads) | **Not allowed** for customers and other vendors by SAP Note 3255746. SAP calls it "the only unpermitted interface so far" and blocks it with a security patch; the suspension of that patch is "available until December 31, 2026" ([SAP, API policy overview](https://assets.dm.ux.sap.com/sap-user-groups/pdfs/260530_sap_api_policy_overview.pdf)). JSSDB does not offer it. |
| ODP over OData | The alternative that the note names. But the [SAP API policy](https://help.sap.com/doc/sap-api-policy/latest/en-US/API_Policy_latest.pdf), section 2.2.2, forbids "systematic and/or large-scale data extraction or replication" outside the ways that SAP endorses. So **have SAP confirm** that your contract covers what you want to read, and how much. |
| SLT writes into a database that is not from SAP, and JSSDB reads that | A documented use of SLT, for the databases that SAP supports as a target. It needs a license for SLT that covers it. |
| Reading the database below an SAP system directly | Depends on the license of the database; a runtime license usually does not allow it. |

The policy also limits what AI agents may do with interfaces of SAP on their own. AICA only writes the model; the platform reads by a fixed schedule.

## Through a service (ODP over OData)

In the SAP system somebody creates a service in the gateway (transaction `SEGW`) for an extractor, a CDS view for data extraction or an object of BW, and gives a user the right to read it. Use a user of its own for each project that reads: the system remembers who has subscribed to changes.

```
jssdb app quelle    verkauf sap "odata:https://LESER@sap.firma.de:44300/sap/opu/odata/SAP/ZKUNDEN_SRV?sap-client=100"
jssdb app quelle    verkauf sap                                              list the sets of rows
jssdb app vorschlag verkauf AttrOf0CUSTOMER --quelle sap --name kunden       propose a model for one of them
```

The table of `rohdaten` names the set of rows with `entitaet`. Everything else is as with [messages](streams.md): paths to values, `aus_nachricht: nummer`, wrong rows set aside.

```yaml
tabelle: kunden_roh
art: rohdaten
quelle: sap
entitaet: AttrOf0CUSTOMER
felder:
  kunde: {typ: text, spalte: KUNNR}
  name: {typ: text, spalte: NAME1}
  nummer: {typ: ganzzahl, aus_nachricht: nummer}
  aenderung: {typ: text, spalte: ODQ_CHANGEMODE}
  aenderung_zaehler: {typ: ganzzahl, spalte: ODQ_ENTITYCNTR}
```

**The first run reads everything and asks the system to collect changes from then on.** Each further run follows the link that came with the last answer, page by page. The link is stored in one step with the rows, so a run that fails or crashes asks for the same changes again. The table gets the changes as they are:

| `ODQ_CHANGEMODE` | `ODQ_ENTITYCNTR` | Meaning |
|---|---|---|
| `C` | 1 | new |
| `U` | -1, then 1 | the old row, then the new one |
| `D` | -1 or 0 | deleted |

`vorschlag` makes a `bestand` of them that leaves out the old rows and drops deleted ones, see [changes instead of rows](platform.md#changes-instead-of-rows). That is wrong for sources that send only differences (additive delta): there the measures need `aktualisieren: addieren`. The proposal asks about it.

- **If the system no longer knows the link,** the run says so. `jssdb app ausfuehren verkauf --tabelle kunden_roh` reads everything anew. A change of the fields in the model does that by itself. Links live only as long as the queue in SAP keeps them, so run at least daily.
- **A service without such links** works too: then each run reads everything and replaces the table if something differs.
- **`alle_sekunden` leaves these tables out,** because each question is work for the SAP system. Use `alle_minuten` or `taeglich`.
- **All rows of the first run** pass through memory in pieces of about half a million.
- **Addresses:** `https`, with a user and a password. Unencrypted `http` needs `--unverschluesselt`. Certificates of your own authority: `--ca DATEI`. Not possible: OAuth, single sign-on, a proxy, OData version 4.
- Dates arrive as `datum` or `zeitpunkt` in UTC.

## Through SLT and a database

The SAP LT Replication Server copies tables as they change into a database, for example SQL Server or Db2. JSSDB reads that database [like any other](platform.md#databases-as-sources), without touching the SAP system.

As it comes, SLT deletes in the target what was deleted in the source. Then a copy without `neu_ab` is right, and nothing special is needed.

For large tables people set SLT up so that a deleted row stays and is only marked, with a column for the kind of the change and one for its time. The names are up to them, such as `IUUC_OPERATION`, or `ZZSLTFLAG` and `ZZSLTTIMESTAMP`. `vorschlag` recognizes a column with `OPERAT` or with `SLT` and `FLAG` in its name that holds only the letters of SLT (`I`, `U`, `D`, `N`, `A`, `M`), and proposes:

- a `bestand` that drops rows marked with `D`; those marked with `A` (archived) stay, and it asks whether they should,
- `neu_ab` with the column for the time, if that is a whole number, a date or a time.

A time with decimals, such as `20261231080000.1234567`, is too long for a number here. Convert it in the query, best into a real time of the database, because then `ueberlappung` counts minutes; with a number such as `20261231080000` it does not reach back over midnight.

## What was tried

- **The service:** a stand-in in the automatic tests (crates/jssdb-platform/tests/odata.rs) with pages, links that name another server, all kinds of changes, a failure between two pages and a forgotten link.
- **SLT:** tables with such columns in PostgreSQL, in the automatic tests.

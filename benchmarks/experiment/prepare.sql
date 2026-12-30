-- Stage 1 of docs/experiments/joint-choice.md: every tenth row of the ClickBench data set, in its
-- original order, as a DuckDB table for checking and as a CSV for JSSDB. Run it in a directory with
-- https://datasets.clickhouse.com/hits_compatible/hits.parquet:
--   duckdb hits.duckdb -c ".read PATH/prepare.sql"
CREATE OR REPLACE TABLE hits AS
SELECT WatchID, Title, make_timestamp(EventTime * 1000000) AS EventTime,
       DATE '1970-01-01' + EventDate::INTEGER AS EventDate, CounterID, ClientIP, RegionID, UserID, URL, IsRefresh,
       ResolutionWidth, MobilePhone, MobilePhoneModel, TraficSourceID, SearchEngineID, SearchPhrase, AdvEngineID,
       WindowClientWidth, WindowClientHeight, IsLink, IsDownload, DontCountHits, RefererHash, URLHash
FROM read_parquet('hits.parquet', binary_as_string = true, file_row_number = true)
WHERE file_row_number % 10 = 0
ORDER BY file_row_number;

COPY (
    SELECT * REPLACE (epoch(EventTime)::BIGINT AS EventTime, EventDate - DATE '1970-01-01' AS EventDate)
    FROM hits ORDER BY rowid
) TO 'hits.csv' (HEADER, DELIMITER ',', QUOTE '"', ESCAPE '"');

SELECT count(*) AS rows, count(*) FILTER (CounterID = 62) AS counter_62, count(DISTINCT UserID) AS users FROM hits;

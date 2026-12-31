SELECT r.auftrag, r.position, r.kunde, r.artikel_nr, r.menge, r.umsatz,
  r.menge * a.einkaufspreis AS einsatz,
  EXTRACT(YEAR FROM r.datum) * 100 + EXTRACT(MONTH FROM r.datum) AS monat
FROM auftraege_roh r LEFT JOIN artikel a ON r.artikel_nr = a.artikel_nr

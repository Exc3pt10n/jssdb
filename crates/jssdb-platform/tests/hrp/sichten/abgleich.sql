-- Jede Tabelle mit 'gilt' enthält hier nur, was am Stichtag gilt. So zählt eine Kette nur, wenn alle Glieder gelten.
WITH besetzung AS (
  SELECT os.objekt AS orgeinheit, os.ziel AS planstelle, sc.ziel AS stelle, sp.ziel AS person
  FROM beziehungen AS os
  JOIN beziehungen AS sp ON sp.objekt = os.ziel AND sp.objekt_typ = 'S' AND sp.richtung = 'A' AND sp.art = '008' AND sp.ziel_typ = 'P'
  LEFT JOIN beziehungen AS sc ON sc.objekt = os.ziel AND sc.objekt_typ = 'S' AND sc.richtung = 'B' AND sc.art = '007'
  WHERE os.objekt_typ = 'O' AND os.richtung = 'B' AND os.art = '003'
),
stufen AS (
  SELECT b.objekt_typ, b.objekt, b.art, b.ziel AS qualifikation, COALESCE(a.stufe, 0) AS stufe
  FROM beziehungen AS b LEFT JOIN auspraegungen AS a ON a.zusatz = b.zusatz
  WHERE b.richtung = 'A' AND b.art IN ('031', '032') AND b.ziel_typ = 'Q'
),
verlangt AS (
  -- Die Planstelle erbt von der Stelle. Verlangen beide dasselbe, zählt ihre eigene Stufe, auch eine niedrigere.
  SELECT planstelle, qualifikation, COALESCE(MAX(eigene), MAX(stufe)) AS stufe
  FROM (
    SELECT b.planstelle, s.qualifikation, s.stufe, s.stufe AS eigene FROM besetzung AS b JOIN stufen AS s ON s.objekt = b.planstelle AND s.objekt_typ = 'S'
    UNION ALL
    SELECT b.planstelle, s.qualifikation, s.stufe, NULL FROM besetzung AS b JOIN stufen AS s ON s.objekt = b.stelle AND s.objekt_typ = 'C'
  ) AS alle
  GROUP BY planstelle, qualifikation
)
SELECT b.orgeinheit, b.planstelle, b.stelle, b.person, v.qualifikation,
       1 AS verlangt, CASE WHEN h.stufe >= v.stufe THEN 1 ELSE 0 END AS erfuellt,
       v.stufe AS soll_stufe, h.stufe AS ist_stufe, 1 AS personen
FROM besetzung AS b
JOIN verlangt AS v ON v.planstelle = b.planstelle
LEFT JOIN stufen AS h ON h.objekt_typ = 'P' AND h.objekt = b.person AND h.qualifikation = v.qualifikation AND h.art = '032'

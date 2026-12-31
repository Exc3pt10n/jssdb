-- Planvariante 01, aktiv. SAP speichert jede Verknüpfung in beiden Richtungen, die Abfragen nehmen je eine.
SELECT objekt_typ, objekt, richtung, art, ziel_typ, ziel, gueltig_ab, gueltig_bis, zusatz, prozent
FROM hrp1001_roh
WHERE planvariante = '01' AND status = '1'

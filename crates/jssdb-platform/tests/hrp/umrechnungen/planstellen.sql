-- Planvariante 01, aktiv, deutsch
SELECT objekt AS planstelle, gueltig_ab, gueltig_bis, name AS planstelle_name
FROM hrp1000_roh
WHERE objekt_typ = 'S' AND planvariante = '01' AND status = '1' AND sprache = 'D'

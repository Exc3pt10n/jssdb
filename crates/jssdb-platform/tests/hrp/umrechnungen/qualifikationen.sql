-- Planvariante 01, aktiv, deutsch
SELECT objekt AS qualifikation, gueltig_ab, gueltig_bis, name AS qualifikation_name
FROM hrp1000_roh
WHERE objekt_typ = 'Q' AND planvariante = '01' AND status = '1' AND sprache = 'D'

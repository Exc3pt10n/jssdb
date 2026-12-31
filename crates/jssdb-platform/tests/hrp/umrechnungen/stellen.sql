-- Planvariante 01, aktiv, deutsch
SELECT objekt AS stelle, gueltig_ab, gueltig_bis, name AS stelle_name
FROM hrp1000_roh
WHERE objekt_typ = 'C' AND planvariante = '01' AND status = '1' AND sprache = 'D'

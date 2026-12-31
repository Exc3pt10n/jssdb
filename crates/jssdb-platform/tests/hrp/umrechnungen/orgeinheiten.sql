-- Planvariante 01, aktiv, deutsch
SELECT objekt AS orgeinheit, gueltig_ab, gueltig_bis, name AS orgeinheit_name
FROM hrp1000_roh
WHERE objekt_typ = 'O' AND planvariante = '01' AND status = '1' AND sprache = 'D'

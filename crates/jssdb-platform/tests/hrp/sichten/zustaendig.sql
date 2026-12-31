SELECT n.nutzer, l.ziel AS orgeinheit
FROM beziehungen AS l
JOIN beziehungen AS p ON p.objekt = l.objekt AND p.objekt_typ = 'S' AND p.richtung = 'A' AND p.art = '008' AND p.ziel_typ = 'P'
JOIN nutzer_personen AS n ON n.person = p.ziel
WHERE l.objekt_typ = 'S' AND l.richtung = 'A' AND l.art = '012' AND l.ziel_typ = 'O'

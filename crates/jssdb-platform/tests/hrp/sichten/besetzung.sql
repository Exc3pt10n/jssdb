SELECT os.objekt AS orgeinheit, os.ziel AS planstelle, sc.ziel AS stelle, sp.ziel AS person,
       COALESCE(sp.prozent, 0) AS stellenanteil
FROM beziehungen AS os
LEFT JOIN beziehungen AS sp ON sp.objekt = os.ziel AND sp.objekt_typ = 'S' AND sp.richtung = 'A' AND sp.art = '008' AND sp.ziel_typ = 'P'
LEFT JOIN beziehungen AS sc ON sc.objekt = os.ziel AND sc.objekt_typ = 'S' AND sc.richtung = 'B' AND sc.art = '007'
WHERE os.objekt_typ = 'O' AND os.richtung = 'B' AND os.art = '003'

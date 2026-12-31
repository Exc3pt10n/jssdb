SELECT ziel AS knoten, objekt AS eltern, gueltig_ab, gueltig_bis FROM beziehungen WHERE objekt_typ = 'O' AND richtung = 'B' AND art = '002' AND ziel_typ = 'O'

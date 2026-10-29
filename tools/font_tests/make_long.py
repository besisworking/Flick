# Тот же шрифт с длинной таблицей loca (смещения по 4 байта, indexToLocFormat = 1).
import struct, sys
from fontTools.ttLib.sfnt import SFNTReader, SFNTWriter
source = open(sys.argv[1], 'rb')
reader = SFNTReader(source)
tables = {tag: reader[tag] for tag in reader.keys()}
short = tables['loca']
offsets = [2 * value for value in struct.unpack('>%dH' % (len(short) // 2), short)]
tables['loca'] = struct.pack('>%dI' % len(offsets), *offsets)
head = bytearray(tables['head'])
head[50:52] = struct.pack('>h', 1)
tables['head'] = bytes(head)
with open(sys.argv[2], 'wb') as output:
    writer = SFNTWriter(output, len(tables))
    for tag in sorted(tables):
        writer[tag] = tables[tag]
    writer.close()

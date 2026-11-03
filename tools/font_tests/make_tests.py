# Проверки standard.font: байты проверочного шрифта и эталоны FreeType (без подсказок).
import sys
import freetype
from fontTools.ttLib import TTFont

short = open('test.ttf', 'rb').read()
long_ = open('test_long.ttf', 'rb').read()
font = TTFont('test.ttf')
cmap = font.getBestCmap()
order = font.getGlyphOrder()
hmtx = font['hmtx']

def array(name, values, comment):
    lines = [f'/// {comment}', f'constant Array<uint8> {name} = [']
    lines += [f'    {value},' for value in values[:-1]] + [f'    {values[-1]}', ']', '']
    return lines

out = ['module standard.font', '',
       '// Проверочный шрифт собран fontTools (build_font.py): у каждого глифа своя часть разбора —',
       '// дырка (A), кривые с подразумеваемыми точками (O), контур без точек на кривой (S),',
       '// составной глиф со сдвигом и масштабом (Á = A + ´), символ за пределами BMP (U+1F600,',
       '// cmap формата 12), общая ширина последних глифов в hmtx. Эталоны картинок дал FreeType',
       '// (растеризатор с точной площадью, без подсказок).', '']
out += array('TestFont', list(short), 'Шрифт с короткой таблицей `loca`.')
out += array('TestFontLongOffsets', list(long_), 'Тот же шрифт с длинной таблицей `loca`.')
positioning = open('test_positioning.ttf', 'rb').read()
out += array('TestFontPositioning', list(positioning), 'Тот же шрифт с кернингом в `GPOS` (пары глифов, классов, расширение) вместо `kern`.')

face = freetype.Face('test.ttf')
cases = [('A', 0x41, 20), ('O', 0x4F, 20), ('S', 0x53, 20), ('Aacute', 0xC1, 20),
         ('Smile', 0x1F600, 16), ('Bar', 0x7C, 20), ('Missing', 0x2603, 20), ('BigO', 0x4F, 48)]
rendered = []
for name, code, ppem in cases:
    face.set_char_size(0, ppem * 64, 72, 72)
    face.load_char(code, freetype.FT_LOAD_RENDER | freetype.FT_LOAD_NO_HINTING)
    bitmap = face.glyph.bitmap
    pixels = []
    for row in range(bitmap.rows):
        pixels += bitmap.buffer[row * bitmap.pitch: row * bitmap.pitch + bitmap.width]
    rendered.append((name, code, ppem, bitmap.width, bitmap.rows, face.glyph.bitmap_left, face.glyph.bitmap_top))
    out += array(f'Expected{name}', pixels or [0], f'FreeType: «{name}» при {ppem} точках на эм, {bitmap.width}×{bitmap.rows}.')

def glyph_of(code):
    return order.index(cmap[code]) if code in cmap else 0

out += ['/// Картинка глифа совпадает с эталоном: размеры и место — точно, покрытие — с допуском в',
        '/// несколько ступеней (FreeType округляет контур до 1/64 точки).',
        'may_block function boolean MatchesReference(Font font, uint32 character, float32 pixels, Array<uint8> expected, uint32 width, uint32 height, int32 left, int32 top)',
        '{',
        '    region frame capacity 65536',
        '    {',
        '        let glyph = font.GlyphOf(character)',
        '        let bitmap = match (font.RenderGlyph(frame, glyph, font.ScaleForPixelsPerEm(pixels)))',
        '        {',
        '            Ok(bitmap) => bitmap',
        '            Error(_) => return false',
        '        }',
        '        if (bitmap.width != width || bitmap.height != height || bitmap.left != left || bitmap.top != top)',
        '        {',
        '            Console.PrintLine(bitmap.width)',
        '            Console.PrintLine(bitmap.height)',
        '            Console.PrintLine(bitmap.left)',
        '            Console.PrintLine(bitmap.top)',
        '            return false',
        '        }',
        '        mutable uint32 worst = 0',
        '        mutable uint64 total = 0',
        '        for (let place in 0..bitmap.coverage.count)',
        '        {',
        '            let mine = uint32.From(bitmap.coverage[place])',
        '            let theirs = uint32.From(expected[place])',
        '            let difference = mine.Maximum(theirs) - mine.Minimum(theirs)',
        '            worst = worst.Maximum(difference)',
        '            total = total + uint64.From(difference)',
        '        }',
        '        if (worst > 12 || total > uint64.From(bitmap.coverage.count) * 2)',
        '        {',
        '            Console.PrintLine(worst)',
        '            Console.PrintLine(total)',
        '            return false',
        '        }',
        '    }',
        '    return true',
        '}', '']

def font_value(name):
    return f'''    let font = match (Font.Parse({name}))
    {{
        Ok(font) => font
        Error(_) => return false
    }}'''

# Метрики и номера глифов.
checks = []
for code in [0x41, 0x4F, 0x53, 0xB4, 0xC1, 0x1F600, 0x20, 0x7C, 0x42, 0x2603, 0x10FFFF]:
    checks.append(f'font.GlyphOf({code}) == {glyph_of(code)}')
for index in range(len(order)):
    advance, bearing = hmtx[order[index]]
    checks.append(f'font.Advance({index}) == {advance}')
    checks.append(f'font.BearingLeft({index}) == {bearing}')
out += ['/// Номера глифов (cmap 4 и 12) и метрики (hmtx, общая ширина последних глифов).',
        'may_block function boolean MetricsMatch(Array<uint8> bytes)', '{', font_value('bytes')]
for check in checks:
    out += [f'    if (!({check}))', '    {', f'        Console.PrintLine("failed: {check}")', '        return false', '    }']
head = font['head']; hhea = font['hhea']
out += [f'    return font.UnitsPerEm() == {head.unitsPerEm} && font.Ascent() == {hhea.ascent} && font.Descent() == {hhea.descent} && font.LineGap() == {hhea.lineGap} && font.GlyphCount() == {len(order)}',
        '}', '']

out += ['test FontTablesAreRead', '{',
        '    Test.Expect(MetricsMatch(TestFont))',
        '    Test.Expect(MetricsMatch(TestFontLongOffsets))', '}', '']

out += ['test GlyphsMatchFreeType', '{']
for name, code, ppem, width, rows, left, top in rendered:
    out.append(f'    Test.Expect(GlyphMatches(TestFont, {code}, {ppem}.0, Expected{name}, {width}, {rows}, {left}, {top}))')
out += ['    // Длинная `loca` — та же картинка.',
        f'    Test.Expect(GlyphMatches(TestFontLongOffsets, {0xC1}, 20.0, ExpectedAacute, {rendered[3][3]}, {rendered[3][4]}, {rendered[3][5]}, {rendered[3][6]}))',
        '}', '']
out += ['may_block function boolean GlyphMatches(Array<uint8> bytes, uint32 character, float32 pixels, Array<uint8> expected, uint32 width, uint32 height, int32 left, int32 top)',
        '{', font_value('bytes'),
        '    return MatchesReference(font, character, pixels, expected, width, height, left, top)', '}', '']

# Кернинг из GPOS: эталон — HarfBuzz (сдвиг шага первого глифа пары).
import uharfbuzz as hb
hb_font = hb.Font(hb.Face(hb.Blob.from_file_path('test_positioning.ttf')))
characters = [0x41, 0x4F, 0x53, 0x7C, 0x1F600, 0x20, 0x42]
pairs = []
for left in characters:
    for right in characters:
        buf = hb.Buffer(); buf.add_codepoints([left, right]); buf.guess_segment_properties()
        hb.shape(hb_font, buf, {'kern': True})
        first = buf.glyph_infos[0].codepoint
        pairs.append((left, right, buf.glyph_positions[0].x_advance - hb_font.get_glyph_h_advance(first)))
out += ['/// Кернинг из `GPOS` — как у HarfBuzz для всех пар символов «A O S | ☺ пробел B».',
        'test KerningFromPositioningMatchesHarfBuzz', '{',
        '    let font = match (Font.Parse(TestFontPositioning))', '    {', '        Ok(font) => font',
        '        Error(_) =>', '        {', '            Test.Expect(false)', '            return', '        }', '    }']
for left, right, value in pairs:
    out.append(f'    Test.Expect(font.Kerning(font.GlyphOf({left}), font.GlyphOf({right})) == {value})')
out += ['}', '']

# Ошибки разбора.
out += ['test DamagedFontsAreRefused', '{',
        '    uint8 zero = 0',
        '    region frame capacity 8192',
        '    {',
        '        // Не шрифт.',
        '        Test.Expect(IsError(Font.Parse(TestFont[4..100]), FontError.WrongFormat))',
        '        // Обрезанный шрифт: таблицы выходят за файл.',
        '        Test.Expect(IsError(Font.Parse(TestFont[0..600]), FontError.Damaged))',
        '        // Контуры CFF.',
        '        var otto = match (frame.NewArray(TestFont.count, zero))',
        '        {',
        '            Ok(array) => array',
        '            Error(_) => return',
        '        }',
        '        for (let place in 0..TestFont.count)',
        '        {',
        '            otto[place] = TestFont[place]',
        '        }',
        '        otto[0] = 0x4F',
        '        otto[1] = 0x54',
        '        otto[2] = 0x54',
        '        otto[3] = 0x4F',
        '        Test.Expect(IsError(Font.Parse(otto), FontError.Unsupported))',
        '    }',
        '}', '',
        'function boolean IsError(Result<Font, FontError> result, FontError expected)',
        '{',
        '    return match (result)',
        '    {',
        '        Ok(_) => false',
        '        Error(problem) => problem == expected',
        '    }',
        '}', '']
out += ['/// Испорченный шрифт не останавливает программу: разбор и рисование отвечают ошибкой или',
        '/// картинкой. 300 копий проверочного шрифта, в каждой изменены 4 случайных байта.',
        'test DamagedFontsNeverStopTheProgram',
        '{',
        '    uint8 zero = 0',
        '    uint32 rounds = 300',
        '    mutable uint32 seed = 12345',
        '    mutable uint32 parsed = 0',
        '    region frame capacity 65536',
        '    {',
        '        var copy = match (frame.NewArray(TestFont.count, zero))',
        '        {',
        '            Ok(array) => array',
        '            Error(_) => return',
        '        }',
        '        for (let _ in 0..rounds)',
        '        {',
        '            for (let place in 0..TestFont.count)',
        '            {',
        '                copy[place] = TestFont[place]',
        '            }',
        '            for (let _ in 0..4)',
        '            {',
        '                seed = seed.MultiplyWrapping(1664525).AddWrapping(1013904223)',
        '                let place = index.From(seed >> 8) % copy.count',
        '                seed = seed.MultiplyWrapping(1664525).AddWrapping(1013904223)',
        '                copy[place] = uint8.FromWrapping(seed >> 24)',
        '            }',
        '            match (Font.Parse(copy))',
        '            {',
        '                Ok(font) =>',
        '                {',
        '                    parsed = parsed + 1',
        '                    for (let glyph in 0..font.GlyphCount().Minimum(16))',
        '                    {',
        '                        region glyphs capacity 4096',
        '                        {',
        '                            match (font.RenderGlyph(glyphs, glyph, 0.01))',
        '                            {',
        '                                Ok(_) => {}',
        '                                Error(_) => {}',
        '                            }',
        '                        }',
        '                    }',
        '                }',
        '                Error(_) => {}',
        '            }',
        '        }',
        '    }',
        '    // Большая часть копий всё ещё шрифт: испорчены глифы и метрики, а не заголовок.',
        '    Test.Expect(parsed > 100)',
        '}', '']
# Испорченный GPOS: байты меняются только внутри таблицы GPOS, кернинг всех пар глифов.
from fontTools.ttLib.sfnt import SFNTReader
import io
reader = SFNTReader(io.BytesIO(positioning))
gpos_start = reader.tables['GPOS'].offset
gpos_length = reader.tables['GPOS'].length
out += ['/// Испорченная таблица `GPOS` не останавливает программу: 20 копий, в каждой изменены',
        '/// 2 байта таблицы; кернинг пар первых глифов отвечает каким-то числом.',
        'test DamagedPositioningNeverStopsTheProgram', '{',
        '    uint8 zero = 0',
        '    uint32 rounds = 20',
        f'    index start = {gpos_start}',
        f'    index length = {gpos_length}',
        '    mutable uint32 seed = 777',
        '    mutable int64 total = 0',
        '    region frame capacity 65536', '    {',
        '        var copy = match (frame.NewArray(TestFontPositioning.count, zero))', '        {',
        '            Ok(array) => array', '            Error(_) => return', '        }',
        '        for (let place in 0..TestFontPositioning.count)', '        {',
        '            copy[place] = TestFontPositioning[place]', '        }',
        '        for (let _ in 0..rounds)', '        {',
        '            seed = seed.MultiplyWrapping(1664525).AddWrapping(1013904223)',
        '            let first = start + index.From(seed >> 8) % length',
        '            seed = seed.MultiplyWrapping(1664525).AddWrapping(1013904223)',
        '            let second = start + index.From(seed >> 8) % length',
        '            seed = seed.MultiplyWrapping(1664525).AddWrapping(1013904223)',
        '            copy[first] = uint8.FromWrapping(seed >> 24)',
        '            copy[second] = uint8.FromWrapping(seed >> 16)',
        '            match (Font.Parse(copy))', '            {',
        '                Ok(font) =>', '                {',
        '                    for (let left in 0..font.GlyphCount().Minimum(3))', '                    {',
        '                        for (let right in 0..font.GlyphCount().Minimum(3))', '                        {',
        '                            total = total + int64.From(font.Kerning(left, right))', '                        }', '                    }',
        '                }',
        '                Error(_) => {}', '            }',
        '            copy[first] = TestFontPositioning[first]',
        '            copy[second] = TestFontPositioning[second]', '        }', '    }',
        '    Test.Expect(total != 1)', '}', '']
open(sys.argv[1], 'w').write('\n'.join(out))
for item in rendered: print(item)

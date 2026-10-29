# Проверочный шрифт для standard.font: несколько глифов, каждый проверяет свою часть разбора.
import sys
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib.tables._g_l_y_f import GlyphComponent

UPEM = 1000
fb = FontBuilder(UPEM, isTTF=True)
order = [".notdef", "A", "O", "S", "acute", "Aacute", "smile", "space", "bar"]
fb.setupGlyphOrder(order)
fb.setupCharacterMap({0x41: "A", 0x4F: "O", 0x53: "S", 0xB4: "acute", 0xC1: "Aacute",
                      0x1F600: "smile", 0x20: "space", 0x7C: "bar"})

def draw(build):
    pen = TTGlyphPen(None)
    build(pen)
    return pen.glyph()

def notdef(pen):
    pen.moveTo((50, 0)); pen.lineTo((450, 0)); pen.lineTo((450, 700)); pen.lineTo((50, 700)); pen.closePath()
    pen.moveTo((100, 50)); pen.lineTo((100, 650)); pen.lineTo((400, 650)); pen.lineTo((400, 50)); pen.closePath()

def letter_a(pen):
    # Треугольник с дыркой (два контура, обход разный).
    pen.moveTo((20, 0)); pen.lineTo((300, 700)); pen.lineTo((580, 0)); pen.lineTo((460, 0))
    pen.lineTo((400, 160)); pen.lineTo((200, 160)); pen.lineTo((140, 0)); pen.closePath()
    pen.moveTo((240, 260)); pen.lineTo((300, 430)); pen.lineTo((360, 260)); pen.closePath()

def letter_o(pen):
    # Кривые второго порядка: подряд идущие внеконтурные точки (точка между ними — подразумеваемая).
    pen.moveTo((300, 0))
    pen.qCurveTo((40, 0), (40, 360), (300, 720))
    pen.qCurveTo((560, 720), (560, 360), (300, 0))
    pen.closePath()
    pen.moveTo((300, 110))
    pen.qCurveTo((440, 110), (440, 360), (300, 610))
    pen.qCurveTo((160, 610), (160, 360), (300, 110))
    pen.closePath()

def letter_s(pen):
    # Контур только из внеконтурных точек: первая точка — внеконтурная.
    pen.qCurveTo((100, 100), (500, 100), (500, 600), (100, 600), None)
    pen.closePath()

def acute(pen):
    pen.moveTo((250, 750)); pen.lineTo((330, 750)); pen.lineTo((420, 900)); pen.lineTo((340, 900)); pen.closePath()

def smile(pen):
    pen.moveTo((100, 100)); pen.lineTo((900, 100)); pen.lineTo((500, 800)); pen.closePath()

def bar(pen):
    pen.moveTo((230, -200)); pen.lineTo((270, -200)); pen.lineTo((270, 800)); pen.lineTo((230, 800)); pen.closePath()

glyphs = {
    ".notdef": draw(notdef), "A": draw(letter_a), "O": draw(letter_o), "S": draw(letter_s),
    "acute": draw(acute), "smile": draw(smile), "space": draw(lambda pen: None), "bar": draw(bar),
}
# Составной глиф: A и ударение со сдвигом и масштабом по x.
from fontTools.ttLib.tables._g_l_y_f import Glyph
aacute = Glyph()
aacute.numberOfContours = -1
first = GlyphComponent(); first.glyphName = "A"; first.x = 0; first.y = 0; first.flags = 0
second = GlyphComponent(); second.glyphName = "acute"; second.x = 30; second.y = -40; second.flags = 0
second.transform = [[1.5, 0], [0, 1]]
aacute.components = [first, second]
glyphs["Aacute"] = aacute
fb.setupGlyf(glyphs)
metrics = {name: (600, 0) for name in order}
metrics["space"] = (500, 0); metrics["bar"] = (500, 230); metrics["smile"] = (1000, 100)
# Левые отступы — по рамке глифа.
glyf = fb.font["glyf"]
for name in order:
    glyph = glyf[name]
    glyph.recalcBounds(glyf)
    left = getattr(glyph, "xMin", 0)
    metrics[name] = (metrics[name][0], left)
fb.setupHorizontalMetrics(metrics)
fb.setupHorizontalHeader(ascent=900, descent=-250, lineGap=50)
fb.setupNameTable({"familyName": "FlickTest", "styleName": "Regular"})
fb.setupOS2(sTypoAscender=900, sTypoDescender=-250, usWinAscent=900, usWinDescent=250)
fb.setupPost()
# Кернинг (старая таблица kern, формат 0): пары A·O, O·A, A·smile.
from fontTools.ttLib import newTable
from fontTools.ttLib.tables._k_e_r_n import KernTable_format_0
kern = newTable('kern')
kern.version = 0
subtable = KernTable_format_0()
subtable.version = 0
subtable.coverage = 1
subtable.format = 0
subtable.kernTable = {('A', 'O'): -50, ('O', 'A'): -40, ('A', 'smile'): 30, ('S', 'S'): -5}
kern.kernTables = [subtable]
if len(sys.argv) > 2 and sys.argv[2] == "positioning":
    # Кернинг в GPOS вместо kern: пары глифов (формат 1), пары классов (формат 2) и поиск
    # через расширение (тип 9).
    from fontTools.feaLib.builder import addOpenTypeFeaturesFromString
    addOpenTypeFeaturesFromString(fb.font, """
languagesystem DFLT dflt;
@Round = [O S];
@Tall = [A bar];
lookup Pairs {
    pos A O -60;
    pos A smile 25;
    pos O A -45;
} Pairs;
lookup Classes {
    pos @Round @Tall -20;
} Classes;
lookup Extended useExtension {
    pos S S -7;
} Extended;
feature kern {
    lookup Pairs;
    lookup Classes;
    lookup Extended;
} kern;
""")
else:
    fb.font['kern'] = kern
if len(sys.argv) > 2 and sys.argv[2] == "long":
    # Глифы без выравнивания по 2 байта: смещения нечётные — таблица loca длинная.
    fb.font["glyf"].padding = 1
fb.save(sys.argv[1])

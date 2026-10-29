# Проверочный шрифт для `standard.font`

`library/standard/font/font_tests.flick` собран этими скриптами (нужны `fonttools`,
`freetype-py` и `uharfbuzz`):

```
python build_font.py test.ttf          # шрифт с короткой loca и таблицей kern
python make_long.py test.ttf test_long.ttf   # тот же шрифт с длинной loca
python build_font.py test_positioning.ttf positioning   # кернинг в GPOS вместо kern
python make_tests.py ../../library/standard/font/font_tests.flick
flick format ../../library/standard/font
```

`make_tests.py` записывает байты обоих шрифтов, метрики и номера глифов (по fontTools) и
эталонные картинки глифов (FreeType, без подсказок), кернинг из `GPOS` (HarfBuzz).

# rockjumper 0.27.6 (PGO) on javascript-zoo a17d4e0a, against V8 15.9.128.11

rockjumper scores 170238, V8 143658, so rockjumper is 1.19 times as fast. It is faster on 9 of 17 tests, even on 1 and slower on 7. Each engine ran 6 times. A test's score is the average of its runs, the total is the geometric mean of all tests. rockjumper's runs scored 169201 to 170834 in 28 s each, V8's 143416 to 143996 in 28 s. Measured on macOS 27.2.1 with Apple M5 Pro.

| test | score | V8 | rockjumper / V8 |
| --- | ---: | ---: | ---: |
| Richards | 88784 | 74175 | 1.20 |
| DeltaBlue | 219990 | 240572 | 0.91 |
| Crypto | 116112 | 119396 | 0.97 |
| RayTrace | 356786 | 277866 | 1.28 |
| EarleyBoyer | 179317 | 205474 | 0.87 |
| RegExp | 28714 | 27014 | 1.06 |
| Splay | 103074 | 62500 | 1.65 |
| SplayLatency | 300771 | 60952 | 4.93 |
| NavierStokes | 84980 | 84708 | 1.00 |
| PdfJS | 191274 | 194204 | 0.98 |
| Mandreel | 148499 | 144191 | 1.03 |
| MandreelLatency | 415433 | 293247 | 1.42 |
| Gameboy | 244687 | 248187 | 0.99 |
| CodeLoad | 174654 | 135561 | 1.29 |
| Box2D | 278744 | 271866 | 1.03 |
| zlib | 156470 | 162457 | 0.96 |
| Typescript | 350944 | 365350 | 0.96 |

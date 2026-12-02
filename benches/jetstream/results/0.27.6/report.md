# rockjumper 0.27.6 (PGO) on JetStream 06785cf, against V8 15.9.128.11

rockjumper scores 523.21, V8 494.23, so rockjumper is 1.06 times as fast. It is faster on 42 of 75 workloads, even on 3 and slower on 30. Each engine ran 6 times. A workload's score is the average of its runs, the total is the geometric mean of all workloads. rockjumper's runs scored 521.26 to 524.75 in 39 s each, V8's 489.52 to 497.90 in 42 s. Measured on macOS 27.2.1 with Apple M5 Pro.

| workload | score | V8 | rockjumper / V8 | times in ms |
| --- | ---: | ---: | ---: | --- |
| 8bitbench-wasm | 54.02 | 52.25 | 1.03 | First 97.32, Worst 90.41, Average 90.13 |
| acorn-wtb | 148.83 | 155.51 | 0.96 | First 50.25, Worst 29.14, Average 25.95 |
| ai-astar | 1536.56 | 1606.93 | 0.96 | First 4.03, Worst 3.66, Average 2.35 |
| Air | 1518.27 | 1520.74 | 1.00 | First 8.59, Worst 3.23, Average 1.29 |
| argon2-wasm | 393.02 | 401.24 | 0.98 | First 13.81, Worst 12.27, Average 12.15 |
| async-fs | 887.06 | 840.10 | 1.06 | First 7.06, Worst 5.33, Average 4.76 |
| babel-minify-wtb | 251.05 | 242.10 | 1.04 | First 44.93, Worst 15.23, Average 11.56 |
| babel-wtb | 293.24 | 299.34 | 0.98 | First 37.88, Worst 13.58, Average 9.65 |
| Babylon | 2123.10 | 2262.11 | 0.94 | First 6.97, Worst 1.80, Average 1.05 |
| babylon-wtb | 205.37 | 214.18 | 0.96 | First 37.69, Worst 21.32, Average 18.01 |
| babylonjs-scene-es6 | 141.86 | 128.39 | 1.10 | First 56.15, Worst 27.93, Average 27.93 |
| babylonjs-startup-es6 | 80.41 | 49.95 | 1.61 | First 64.47, Worst 61.71, Average 60.43 |
| Basic | 2329.17 | 2339.28 | 1.00 | First 4.43, Worst 1.72, Average 1.30 |
| bigint-noble-ed25519 | 336.89 | 327.01 | 1.03 | First 21.21, Worst 13.14, Average 11.74 |
| Box2D | 1077.38 | 1087.34 | 0.99 | First 15.18, Worst 3.24, Average 2.03 |
| cdjs | 671.60 | 655.10 | 1.03 | First 10.30, Worst 6.68, Average 6.00 |
| chai-wtb | 608.00 | 527.45 | 1.15 | First 13.15, Worst 7.15, Average 5.91 |
| crypto | 3095.68 | 2388.43 | 1.30 | First 3.14, Worst 1.27, Average 1.06 |
| Dart-flute-todomvc-wasm | 94.10 | 102.95 | 0.91 | First 84.02, Worst 47.25, Average 37.83 |
| delta-blue | 3151.78 | 3290.48 | 0.96 | First 3.83, Worst 1.04, Average 1.00 |
| dotnet-aot-wasm | 68.69 | 77.25 | 0.89 | First 128.55, Worst 55.73, Average 53.83 |
| dotnet-interp-wasm | 33.48 | 30.27 | 1.11 | First 223.09, Worst 123.10, Average 121.31 |
| doxbee-async | 2119.00 | 2505.03 | 0.85 | First 4.54, Worst 2.15, Average 1.35 |
| doxbee-promise | 1340.15 | 1380.81 | 0.97 | First 4.26, Worst 4.74, Average 2.59 |
| earley-boyer | 1947.98 | 2090.24 | 0.93 | First 3.60, Worst 2.87, Average 1.64 |
| espree-wtb | 222.56 | 225.80 | 0.99 | First 29.90, Worst 21.06, Average 18.01 |
| esprima-next-wtb | 252.40 | 257.94 | 0.98 | First 25.93, Worst 19.23, Average 15.60 |
| first-inspector-code-load | 720.85 | 531.09 | 1.36 | First 7.43, Worst 6.89, Average 6.52 |
| FlightPlanner | 2362.68 | 2138.56 | 1.10 | First 3.89, Worst 2.29, Average 1.06 |
| gaussian-blur | 1087.86 | 1000.51 | 1.09 | First 6.03, Worst 4.09, Average 3.94 |
| gbemu | 347.70 | 342.80 | 1.01 | First 29.76, Worst 12.49, Average 8.00 |
| hash-map | 1509.75 | 1590.73 | 0.95 | First 6.86, Worst 3.21, Average 1.66 |
| j2cl-box2d-wasm | 387.60 | 341.19 | 1.14 | First 18.08, Worst 11.56, Average 10.28 |
| js-tokens | 795.51 | 739.69 | 1.08 | First 10.36, Worst 5.12, Average 4.68 |
| jsdom-d3-startup | 50.00 | 38.77 | 1.29 | First 96.73, Worst 111.41, Average 92.94 |
| json-parse-inspector | 1214.68 | 700.43 | 1.73 | First 4.00, Worst 4.49, Average 3.89 |
| json-stringify-inspector | 1890.64 | 1493.07 | 1.27 | First 2.85, Worst 2.65, Average 2.46 |
| Kotlin-compose-wasm | 14.34 | 16.08 | 0.89 | First 490.66, Worst 303.78, Average 284.64 |
| lazy-collections | 668.16 | 610.94 | 1.09 | First 7.78, Worst 8.21, Average 6.64 |
| mandreel | 313.46 | 312.93 | 1.00 | First 27.34, Worst 13.19, Average 11.26 |
| ML | 319.22 | 325.69 | 0.98 | First 18.20, Worst 14.90, Average 14.17 |
| mobx-startup | 471.23 | 461.47 | 1.02 | First 12.07, Worst 10.90, Average 9.08 |
| multi-inspector-code-load | 1065.86 | 846.74 | 1.26 | First 7.73, Worst 6.94, Average 1.93 |
| navier-stokes | 1731.61 | 1786.80 | 0.97 | First 5.70, Worst 2.18, Average 1.96 |
| octane-code-load | 3001.33 | 2602.92 | 1.15 | First 2.46, Worst 1.57, Average 1.20 |
| OfflineAssembler | 624.70 | 599.79 | 1.04 | First 12.42, Worst 8.17, Average 5.06 |
| pdfjs | 550.31 | 610.53 | 0.90 | First 16.63, Worst 8.79, Average 5.14 |
| postcss-wtb | 97.73 | 88.93 | 1.10 | First 78.22, Worst 43.21, Average 39.63 |
| prettier-wtb | 188.21 | 185.18 | 1.02 | First 54.88, Worst 20.70, Average 16.51 |
| prismjs-startup-es6 | 907.57 | 915.62 | 0.99 | First 9.33, Worst 4.76, Average 3.77 |
| proxy-mobx | 2727.36 | 3061.53 | 0.89 | First 4.89, Worst 1.26, Average 1.01 |
| proxy-vue | 2186.73 | 1726.64 | 1.27 | First 4.41, Worst 2.06, Average 1.34 |
| raytrace | 1354.95 | 1236.99 | 1.10 | First 6.91, Worst 3.08, Average 2.39 |
| raytrace-private-class-fields | 1237.84 | 999.41 | 1.24 | First 8.16, Worst 3.28, Average 2.49 |
| raytrace-public-class-fields | 1280.11 | 1077.78 | 1.19 | First 7.32, Worst 3.35, Average 2.43 |
| regexp-octane | 1472.23 | 1314.32 | 1.12 | First 3.37, Worst 3.64, Average 3.19 |
| richards | 1970.38 | 1705.19 | 1.16 | First 4.09, Worst 2.04, Average 1.96 |
| richards-wasm | 571.43 | 567.41 | 1.01 | First 9.48, Worst 8.51, Average 8.32 |
| source-map-wtb | 758.40 | 681.27 | 1.11 | First 11.22, Worst 5.37, Average 4.77 |
| splay | 750.94 | 480.66 | 1.56 | First 5.32, Worst 10.58, Average 5.25 |
| sqlite3-wasm | 154.62 | 162.41 | 0.95 | First 50.16, Worst 26.58, Average 25.36 |
| stanford-crypto-aes | 1106.74 | 1005.41 | 1.10 | First 5.66, Worst 4.48, Average 3.63 |
| stanford-crypto-pbkdf2 | 2129.78 | 1962.41 | 1.09 | First 3.20, Worst 2.18, Average 1.85 |
| stanford-crypto-sha256 | 2454.02 | 1900.61 | 1.29 | First 2.89, Worst 1.93, Average 1.52 |
| Sunspider | 1779.86 | 1712.45 | 1.04 | First 4.36, Worst 2.53, Average 2.01 |
| sync-fs | 916.34 | 957.89 | 0.96 | First 6.86, Worst 5.50, Average 4.31 |
| threejs | 184.54 | 149.78 | 1.23 | First 119.61, Worst 14.48, Average 11.49 |
| transformersjs-bert-wasm | 93.49 | 120.92 | 0.77 | First 194.18, Worst 28.36, Average 27.78 |
| tsf-wasm | 437.46 | 454.15 | 0.96 | First 16.66, Worst 9.77, Average 9.17 |
| typescript-lib | 13.23 | 14.55 | 0.91 | First 378.00 |
| UniPoker | 1634.19 | 1778.39 | 0.92 | First 4.65, Worst 2.88, Average 2.15 |
| validatorjs | 984.11 | 896.82 | 1.10 | First 14.16, Worst 3.84, Average 2.41 |
| web-ssr | 559.27 | 423.01 | 1.32 | First 9.04, Worst 9.43, Average 8.38 |
| WSL | 10.57 | 11.88 | 0.89 | Stdlib 174.06, MainRun 1286.46 |
| zlib-wasm | 177.33 | 179.26 | 0.99 | First 31.92, Worst 27.12, Average 25.91 |

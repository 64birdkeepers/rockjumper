# rockjumper

A JavaScript and WebAssembly engine in Rust, with an interpreter and two compiling tiers for arm64
and x64.\
[Try the WebAssembly build in your browser](https://64birdkeepers.github.io/rockjumper/)

| | V8 | rockjumper |
|---|---|---|
| Language | C++, Rust | Rust |
| Performance | The reference<sup>1</sup> | On par in JetStream and Octane, faster in many of their workloads<sup>1,2</sup> |
| Machine code | Own backends for x64, ia32, arm, arm64, riscv64, loong64, ppc64, s390x and mips64 | Own backends for arm64 and x64 |
| Tiers | Ignition, Sparkplug, Maglev, TurboFan | Interpreter, Fast, Peak |
| Garbage collector | Generational and moves objects | Generational and Immix-like, never moves objects |
| WebAssembly tiers | Liftoff, then Turboshaft. The DrumBrake interpreter when JIT-less | Baseline compiler, then an optimizing compiler on the JavaScript backend. The interpreter when JIT-less or the baseline declines a body |
| test262.fyi | 97.65%<sup>3</sup> | 99.27%<sup>4</sup> |

<sup>1</sup> [JetStream](https://github.com/64birdkeepers/rockjumper/blob/main/benches/jetstream/results/0.27.6/report.md) and [Octane](https://github.com/64birdkeepers/rockjumper/blob/main/benches/zoo/results/0.27.6/report.md) reports\
<sup>2</sup> Compiled with PGO\
<sup>3</sup> [test262.fyi](https://test262.fyi)\
<sup>4</sup> [test262.fyi runner](https://github.com/64birdkeepers/rockjumper/blob/main/tests/test262-fyi/results/0.27.6/report.md) report

## Shell

```sh
git clone https://github.com/64birdkeepers/rockjumper
cd rockjumper
cargo build --release -p rockjumper_cli
target/release/rockjumper -e 'print(1 + 2)'
target/release/rockjumper script.js
target/release/rockjumper --help
```

`cargo xtask pgo` builds it with profile-guided optimization.

## Library

```rust
use rockjumper::Engine;
// use rockjumper::host::Config;

fn main() -> Result<(), rockjumper::Uncaught> {
    // Settings fixed for the engine's life go in a Config
    let mut engine = Engine::new();
    // let mut engine = Engine::with_config(Config {
    //     jit: false, // the interpreters alone, as --jitless
    //     ..Config::default()
    // });

    // Limits can be changed while the engine runs
    // engine.set_memory_budget(512 << 20); // heap and buffers, a catchable RangeError past it
    // engine.set_stack_budget(4 << 20); // stack from the engine's entry, a RangeError past it
    // engine.set_step_budget(1_000_000); // loop turns, past it the program ends and no try catches it

    let answer = engine.eval_to_string("[1, 2, 3].map(x => x * 2).reduce((a, b) => a + b)")?;
    assert_eq!(answer, "12");
    Ok(())
}
```

Building the library requires nightly Rust:

```toml
# rust-toolchain.toml
[toolchain]
channel = "nightly-2026-12-01"
```

```toml
# Cargo.toml
[dependencies]
rockjumper = "0.27"

# Optional. Makes rockjumper faster, but builds take longer
[profile.release]
lto = "fat"
codegen-units = 1
```

```toml
# .cargo/config.toml
# Needed only when building for x64 Linux. Rust omits frame pointers there,
# and without them stack traces (error.stack) lose the frames of JIT-compiled functions
[target.x86_64-unknown-linux-gnu]
rustflags = ["-C", "force-frame-pointers=yes"]

# Needed only when building for WebAssembly. The interpreter is built on
# tail calls, which WebAssembly only has with this feature
[target.wasm32-unknown-unknown]
rustflags = ["-C", "target-feature=+tail-call"]
```

## Security

The JIT compiler, the garbage collector and the SIMD scanner rely on unsafe code. This code has been tested with Miri (where applicable), Fuzzilli and Claude Mythos, and testing is ongoing. Keep in mind that rockjumper is still in an early stage of development.

## LLM use

rockjumper is developed with LLM assistance.

## License

MPL 2.0, see [LICENSE](https://github.com/64birdkeepers/rockjumper/blob/main/LICENSE). The
Unicode and CLDR data in the engine is under the
[Unicode License](https://github.com/64birdkeepers/rockjumper/blob/main/LICENSE-UNICODE), the data
from ICU also under [ICU's license](https://github.com/64birdkeepers/rockjumper/blob/main/LICENSE-ICU),
and ICU's word dictionaries also under
[their own](https://github.com/64birdkeepers/rockjumper/blob/main/LICENSE-DICTIONARIES).

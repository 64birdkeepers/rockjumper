// The rockjumper shell as a Fuzzilli target, built with `--features fuzzilli` and trace-pc-guard
// instrumentation, run with `--reprl` (README.md beside it). `cargo xtask fuzz build` copies it
// into Sources/Fuzzilli/Profiles/ and names it in Profile.swift's `profiles`.

/// The shell's switches, drawn again for each process under `--argumentRandomization`, so every
/// tier, its parts and the collector's checks are fuzzed on their own as well.
func rockjumperProcessArgs(randomize: Bool, isWasmEnabled: Bool) -> [String] {
    var args = [
        "--reprl",
        "--expose-gc",
        "--omit-quit",
        "--allow-natives-syntax",
        "--fuzzing",
        "--harmony",
        "--js-staging",
        // Each of the parallel processes holds its heap to a gigabyte, so a program that fills
        // memory meets the engine's RangeError rather than the machine's limit.
        "--max-old-space-size=1024",
    ]
    if isWasmEnabled {
        args.append("--wasm-staging")
    }
    guard randomize else { return args }
    if probability(0.1) {
        args.append("--jitless")
    } else {
        // Every body compiled at its first call, without the feedback that would wait for it.
        if probability(0.3) {
            args.append("--stress-opt")
        }
        if probability(0.1) {
            args.append("--no-turbofan")
        } else if probability(0.1) {
            args.append("--no-maglev")
        }
        for off in [
            "--no-use-osr", "--no-maglev-osr", "--no-maglev-loop-peeling", "--no-turbo-inlining",
            "--no-turboshaft-loop-unrolling",
        ] where probability(0.1) {
            args.append(off)
        }
        // Compiles on the engine's own thread, in order, so a crash found repeats.
        if probability(0.2) {
            args.append("--single-threaded")
        }
    }
    if probability(0.1) {
        args.append("--gc-interval=\(Int.random(in: 100...2000))")
    }
    if probability(0.2) {
        args.append("--verify-heap")
    }
    if probability(0.1) {
        args.append("--major-gc-only")
    }
    // Majors in part, each marking only what was made or written since the last, which
    // `--verify-heap` checks against a whole walk where it is drawn too.
    if probability(0.25) {
        args.append("--partial-majors=\(Int.random(in: 1...4))")
    }
    if isWasmEnabled && probability(0.2) {
        args.append("--no-wasm-tier-up")
    }
    return args
}

let rockjumperRealmType = ILType.object(
    ofGroup: "Realm", withProperties: ["shared"],
    withMethods: [
        "create", "current", "eval", "global", "owner", "navigate", "detachGlobal", "dispose",
    ])

/// Realms by number, each with a global of its own, and values handed between them.
let rockjumperRealm = ObjectGroup(
    name: "Realm",
    instanceType: rockjumperRealmType,
    properties: ["shared": .jsAnything],
    methods: [
        "create": [] => .integer,
        "current": [] => .integer,
        "eval": [.plain(.integer), .plain(.string)] => .jsAnything,
        "global": [.plain(.integer)] => .object(),
        "owner": [.plain(.object())] => .integer,
        "navigate": [.plain(.integer)] => .undefined,
        "detachGlobal": [.plain(.integer)] => .undefined,
        "dispose": [.plain(.integer)] => .undefined,
    ])

let rockjumperSerializerType = ILType.object(
    ofGroup: "D8Serializer", withMethods: ["serialize", "deserialize"])

/// Structured serialization, whose reader takes whatever bytes it is given.
let rockjumperSerializer = ObjectGroup(
    name: "D8Serializer",
    instanceType: rockjumperSerializerType,
    properties: [:],
    methods: [
        "serialize": [.plain(.jsAnything)] => .jsArrayBuffer,
        "deserialize": [.plain(.jsArrayBuffer)] => .jsAnything,
    ])

let rockjumperD8Type = ILType.object(ofGroup: "D8", withProperties: ["serializer"])

let rockjumperD8 = ObjectGroup(
    name: "D8",
    instanceType: rockjumperD8Type,
    properties: ["serializer": rockjumperSerializerType],
    methods: [:])

let rockjumperProfile = Profile(
    processArgs: { randomize, isWasmEnabled in
        rockjumperProcessArgs(randomize: randomize, isWasmEnabled: isWasmEnabled)
    },

    processArgsReference: nil,

    processEnv: [:],

    maxExecsBeforeRespawn: 1000,

    timeout: Timeout.interval(300, 900),

    codePrefix: """
        """,

    codeSuffix: """
        """,

    ecmaVersion: ECMAScriptVersion.es6,

    startupTests: [
        ("fuzzilli('FUZZILLI_PRINT', 'test')", .shouldSucceed),
        // A fault, an abort, and a Rust panic, which the loop makes an abort.
        ("fuzzilli('FUZZILLI_CRASH', 0)", .shouldCrash),
        ("fuzzilli('FUZZILLI_CRASH', 1)", .shouldCrash),
        ("fuzzilli('FUZZILLI_CRASH', 2)", .shouldCrash),
        // A failed debug check, so the shell is a build with them.
        ("fuzzilli('FUZZILLI_CRASH', 3)", .shouldCrash),
    ],

    // The natives these call are the shell's under --allow-natives-syntax.
    additionalCodeGenerators: [
        (ForceJITCompilationThroughLoopGenerator, 5),
        (ForceTurboFanCompilationGenerator, 15),
        (ForceMaglevCompilationGenerator, 10),
        (CompileBaselineGenerator, 5),
        (ForceOsrGenerator, 10),
        (NeverOptimizeFunctionGenerator, 5),
        (DeoptimizeFunctionGenerator, 5),
        (DeoptimizeNowGenerator, 5),
        (SetForceSlowPathGenerator, 5),
        (V8GcGenerator, 5),
        (V8MajorGcGenerator, 5),
        (V8AllocationTimeoutGenerator, 3),
        (V8SimulateNewspaceFullGenerator, 3),
        (ArrayBufferDetachGenerator, 5),
    ],

    additionalProgramTemplates: WeightedList<ProgramTemplate>([]),

    disabledCodeGenerators: [],

    disabledMutators: [],

    additionalBuiltins: [
        "gc": .function([] => .undefined),
        "Worker": .jsWorkerConstructor,
        "Realm": rockjumperRealmType,
        "d8": rockjumperD8Type,
    ],

    additionalObjectGroups: [
        .jsWorkers, .jsWorkerPrototype, .jsWorkerConstructors, rockjumperRealm, rockjumperD8,
        rockjumperSerializer,
    ],

    additionalEnumerations: [],

    additionalOptionsBags: [],

    optionalPostProcessor: nil
)

// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Why an engine could not start.

/// Why an engine could not be made ([`Engine::try_new`]).
///
/// The one reason is that the system refused its address space
/// ([`StartError::is_address_space`]). Everything else an engine needs it makes from that space.
///
/// [`Engine::try_new`]: crate::Engine::try_new
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartError {
    kind: StartErrorKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartErrorKind {
    AddressSpace,
}

impl StartError {
    pub(crate) const ADDRESS_SPACE: Self = Self {
        kind: StartErrorKind::AddressSpace,
    };

    /// Whether the system refused a cage's address space.
    ///
    /// A 64-bit engine reserves five cages of four gibibytes, and a sixth once WebAssembly makes a
    /// struct or an array.
    #[must_use]
    pub fn is_address_space(self) -> bool {
        self.kind == StartErrorKind::AddressSpace
    }
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            StartErrorKind::AddressSpace => {
                f.write_str("the system refused an engine's address space")
            }
        }
    }
}

impl std::error::Error for StartError {}

/// Calls `each` with every target feature this build was compiled with that the processor lacks,
/// by the compiler's names (`sse4.2`, `popcnt`, `lse`), and with none where it has them all.
///
/// The compiler may use an enabled feature anywhere, and `cc` builds C dependencies for the same
/// processor, so on one without it the process ends in an illegal instruction. Nothing is
/// allocated, so a host can ask before its allocator has started. The shell asks in its
/// executable's first initializer.
///
/// Only features of instructions a compiler picks on its own are asked, and nothing under
/// Rosetta.
pub fn missing_cpu_features(each: impl FnMut(&'static str)) {
    crate::os::cpu::missing(each);
}

// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The text of syntax errors.
//!
//! Programs, tests and tools read these messages, so the templates match the wording the web is
//! written against. A `%` in a template is where its argument goes.

/// One of the parser and scanner message templates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Message {
    /// `Arg string terminates parameters early`.
    ArgStringTerminatesParametersEarly,
    /// `'arguments' is not allowed in class field initializer or static initialization block`.
    ArgumentsDisallowedInInitializerAndStaticBlock,
    /// `Async functions can only be declared at the top level or inside a block.`
    AsyncFunctionInSingleStatementContext,
    /// `'await' is not a valid identifier name in an async function`.
    AwaitBindingIdentifier,
    /// `Illegal await-expression in formal parameters of async function`.
    AwaitExpressionFormalParameter,
    /// `await is only valid in async functions and the top level bodies of modules`.
    AwaitNotInAsyncContext,
    /// `Getter must not have any formal parameters.`
    BadGetterArity,
    /// `Setter must have exactly one formal parameter.`
    BadSetterArity,
    /// `Setter function argument must not be a rest parameter`.
    BadSetterRestParameter,
    /// `Maximum BigInt size exceeded`.
    BigIntTooBig,
    /// `Classes may not have a field named 'constructor'`.
    ConstructorClassField,
    /// `Class constructor may not be an accessor`.
    ConstructorIsAccessor,
    /// `Class constructor may not be an async method`.
    ConstructorIsAsync,
    /// `Class constructor may not be a generator`.
    ConstructorIsGenerator,
    /// `Class constructor may not be a private method`.
    ConstructorIsPrivate,
    /// `Only one underscore is allowed as numeric separator`.
    ContinuousNumericSeparator,
    /// `Missing initializer in % declaration`.
    DeclarationMissingInitializer,
    /// `Private fields can not be deleted`.
    DeletePrivateField,
    /// `A class may only have one constructor`.
    DuplicateConstructor,
    /// `Duplicate export of '%'`.
    DuplicateExport,
    /// `Duplicate __proto__ fields are not allowed in object literals`.
    DuplicateProto,
    /// `Rest element must be last element`.
    ElementAfterRest,
    /// `% loop variable declaration may not have an initializer.`
    ForInOfLoopInitializer,
    /// `Invalid left-hand side in % loop: Must have a single binding.`
    ForInOfLoopMultiBindings,
    /// `The left-hand side of a for-of loop may not be 'async'.`
    ForOfAsync,
    /// `The left-hand side of a for-of loop may not start with 'let'.`
    ForOfLet,
    /// `Generators can only be declared at the top level or inside a block.`
    GeneratorInSingleStatementContext,
    /// `HTML comments are not allowed in modules`.
    HtmlCommentInModule,
    /// `Illegal break statement`.
    IllegalBreak,
    /// `Illegal continue statement: '%' does not denote an iteration statement`.
    IllegalContinue,
    /// `Illegal '%' directive in function with non-simple parameter list`.
    IllegalLanguageModeDirective,
    /// `Illegal return statement`.
    IllegalReturn,
    /// `Import attribute has duplicate key '%'`.
    ImportAttributesDuplicateKey,
    /// `Cannot use new with import`.
    ImportCallNotNewExpression,
    /// `Cannot use 'import.meta' outside a module`.
    ImportMetaOutsideModule,
    /// `import() requires a specifier`.
    ImportMissingSpecifier,
    /// `Cannot use import statement outside a module`.
    ImportOutsideModule,
    /// `Invalid shorthand property initializer`.
    InvalidCoverInitializedName,
    /// `Invalid destructuring assignment target`.
    InvalidDestructuringTarget,
    /// `'%' must not contain escaped characters`.
    InvalidEscapedMetaProperty,
    /// `Keyword must not contain escaped characters`.
    InvalidEscapedReservedWord,
    /// `Invalid hexadecimal escape sequence`.
    InvalidHexEscapeSequence,
    /// `Invalid left-hand side in assignment`.
    InvalidLhsInAssignment,
    /// `Invalid left-hand side in for-loop`.
    InvalidLhsInFor,
    /// `Invalid left-hand side expression in postfix operation`.
    InvalidLhsInPostfixOp,
    /// `Invalid left-hand side expression in prefix operation`.
    InvalidLhsInPrefixOp,
    /// `Invalid module export name: contains unpaired surrogate`.
    InvalidModuleExportName,
    /// `Invalid or unexpected token`.
    InvalidOrUnexpectedToken,
    /// `Private field '%' must be declared in an enclosing class`.
    InvalidPrivateFieldResolution,
    /// `Illegal property in declaration context`.
    InvalidPropertyBindingPattern,
    /// `` `...` must be followed by an assignable reference in assignment contexts ``.
    InvalidRestAssignmentPattern,
    /// `` `...` must be followed by an identifier in declaration contexts ``.
    InvalidRestBindingPattern,
    /// `Invalid Unicode escape sequence`.
    InvalidUnicodeEscapeSequence,
    /// `Invalid 'using' in for-in loop`.
    InvalidUsingInForInLoop,
    /// `Label '%' has already been declared`.
    LabelRedeclaration,
    /// `Labelled function declaration not allowed as the body of a control flow structure`.
    LabelledFunctionDeclaration,
    /// `let is disallowed as a lexically bound name`.
    LetInLexicalBinding,
    /// `Malformed arrow function parameter list`.
    MalformedArrowFunParamList,
    /// `Invalid regular expression: /%/%: %`.
    MalformedRegExp,
    /// `Invalid regular expression flags`.
    MalformedRegExpFlags,
    /// `Function statements require a function name`.
    MissingFunctionName,
    /// `String literal module export names must be followed by a 'from' clause`.
    ModuleExportNameWithoutFromClause,
    /// `Export '%' is not defined in module`.
    ModuleExportUndefined,
    /// `More than one default clause in switch statement`.
    MultipleDefaultsInSwitch,
    /// `Illegal newline after throw`.
    NewlineAfterThrow,
    /// `Missing catch or finally after try`.
    NoCatchOrFinally,
    /// `Illegal continue statement: no surrounding iteration statement`.
    NoIterationStatement,
    /// `Invalid optional chain from new expression`.
    OptionalChainingNoNew,
    /// `Invalid optional chain from super property`.
    OptionalChainingNoSuper,
    /// `Invalid tagged template on optional chain`.
    OptionalChainingNoTemplate,
    /// `Rest parameter must be last formal parameter`.
    ParamAfterRest,
    /// `Duplicate parameter name not allowed in this context`.
    ParamDupe,
    /// `Rest parameter may not have a default initializer`.
    RestDefaultInitializer,
    /// `Single function literal required`.
    SingleFunctionLiteral,
    /// The message for a sloppy function declared outside a block or an `if` body.
    SloppyFunction,
    /// `Classes may not have a static property named 'prototype'`.
    StaticPrototype,
    /// `\8 and \9 are not allowed in strict mode.`
    Strict8Or9Escape,
    /// `Decimals with leading zeros are not allowed in strict mode.`
    StrictDecimalWithLeadingZero,
    /// `Delete of an unqualified identifier in strict mode.`
    StrictDelete,
    /// `Unexpected eval or arguments in strict mode`.
    StrictEvalArguments,
    /// `In strict mode code, functions can only be declared at top level or inside a block.`
    StrictFunction,
    /// `Octal escape sequences are not allowed in strict mode.`
    StrictOctalEscape,
    /// `Octal literals are not allowed in strict mode.`
    StrictOctalLiteral,
    /// `Strict mode code may not include a with statement`.
    StrictWith,
    /// `\8 and \9 are not allowed in template strings.`
    Template8Or9Escape,
    /// `Octal escape sequences are not allowed in template strings.`
    TemplateOctalLiteral,
    /// `Too many arguments in function call (only 65525 allowed)`.
    TooManyArguments,
    /// `Too many parameters in function definition (only 65534 allowed)`.
    TooManyParameters,
    /// `Numeric separators are not allowed at the end of numeric literals`.
    TrailingNumericSeparator,
    /// `Undefined Unicode code-point`.
    UndefinedUnicodeCodePoint,
    /// `Unexpected end of input`.
    UnexpectedEOS,
    /// `Unexpected end of arg string`.
    UnexpectedEndOfArgString,
    /// `Lexical declaration cannot appear in a single-statement context`.
    UnexpectedLexicalDeclaration,
    /// `new.target expression is not allowed here`.
    UnexpectedNewTarget,
    /// `Unexpected private field`.
    UnexpectedPrivateField,
    /// `Unexpected reserved word`.
    UnexpectedReserved,
    /// `Unexpected strict mode reserved word`.
    UnexpectedStrictReserved,
    /// `'super' keyword unexpected here`.
    UnexpectedSuper,
    /// `Unexpected template string`.
    UnexpectedTemplateString,
    /// `Unexpected token '%'`.
    UnexpectedToken,
    /// `Unexpected identifier '%'`.
    UnexpectedTokenIdentifier,
    /// `Unexpected number`.
    UnexpectedTokenNumber,
    /// `Unexpected regular expression`.
    UnexpectedTokenRegExp,
    /// `Unexpected string`.
    UnexpectedTokenString,
    /// The message for a unary operator right before `**`, which needs parentheses.
    UnexpectedTokenUnaryExponentiation,
    /// `Undefined label '%'`.
    UnknownLabel,
    /// `missing ) after argument list`.
    UnterminatedArgList,
    /// `Invalid regular expression: missing /`.
    UnterminatedRegExp,
    /// `Missing } in template expression`.
    UnterminatedTemplateExpr,
    /// `Identifier '%' has already been declared`.
    VarRedeclaration,
    /// `Yield expression not allowed in formal parameter`.
    YieldInParameter,
    /// `Numeric separator can not be used after leading 0.`
    ZeroDigitNumericSeparator,
    /// The message for a program nesting deeper than the parser's stack, a wording of this crate's
    /// own.
    TooDeeplyNested,
}

impl Message {
    /// The template's text, `%` where its arguments go.
    #[must_use]
    pub const fn template(self) -> &'static str {
        match self {
            Self::ArgStringTerminatesParametersEarly => "Arg string terminates parameters early",
            Self::ArgumentsDisallowedInInitializerAndStaticBlock => {
                "'arguments' is not allowed in class field initializer or static initialization block"
            }
            Self::AsyncFunctionInSingleStatementContext => {
                "Async functions can only be declared at the top level or inside a block."
            }
            Self::AwaitBindingIdentifier => {
                "'await' is not a valid identifier name in an async function"
            }
            Self::AwaitExpressionFormalParameter => {
                "Illegal await-expression in formal parameters of async function"
            }
            Self::AwaitNotInAsyncContext => {
                "await is only valid in async functions and the top level bodies of modules"
            }
            Self::BadGetterArity => "Getter must not have any formal parameters.",
            Self::BadSetterArity => "Setter must have exactly one formal parameter.",
            Self::BadSetterRestParameter => "Setter function argument must not be a rest parameter",
            Self::BigIntTooBig => "Maximum BigInt size exceeded",
            Self::ConstructorClassField => "Classes may not have a field named 'constructor'",
            Self::ConstructorIsAccessor => "Class constructor may not be an accessor",
            Self::ConstructorIsAsync => "Class constructor may not be an async method",
            Self::ConstructorIsGenerator => "Class constructor may not be a generator",
            Self::ConstructorIsPrivate => "Class constructor may not be a private method",
            Self::ContinuousNumericSeparator => {
                "Only one underscore is allowed as numeric separator"
            }
            Self::DeclarationMissingInitializer => "Missing initializer in % declaration",
            Self::DeletePrivateField => "Private fields can not be deleted",
            Self::DuplicateConstructor => "A class may only have one constructor",
            Self::DuplicateExport => "Duplicate export of '%'",
            Self::DuplicateProto => "Duplicate __proto__ fields are not allowed in object literals",
            Self::ElementAfterRest => "Rest element must be last element",
            Self::ForInOfLoopInitializer => {
                "% loop variable declaration may not have an initializer."
            }
            Self::ForInOfLoopMultiBindings => {
                "Invalid left-hand side in % loop: Must have a single binding."
            }
            Self::ForOfAsync => "The left-hand side of a for-of loop may not be 'async'.",
            Self::ForOfLet => "The left-hand side of a for-of loop may not start with 'let'.",
            Self::GeneratorInSingleStatementContext => {
                "Generators can only be declared at the top level or inside a block."
            }
            Self::HtmlCommentInModule => "HTML comments are not allowed in modules",
            Self::IllegalBreak => "Illegal break statement",
            Self::IllegalContinue => {
                "Illegal continue statement: '%' does not denote an iteration statement"
            }
            Self::IllegalLanguageModeDirective => {
                "Illegal '%' directive in function with non-simple parameter list"
            }
            Self::IllegalReturn => "Illegal return statement",
            Self::ImportAttributesDuplicateKey => "Import attribute has duplicate key '%'",
            Self::ImportCallNotNewExpression => "Cannot use new with import",
            Self::ImportMetaOutsideModule => "Cannot use 'import.meta' outside a module",
            Self::ImportMissingSpecifier => "import() requires a specifier",
            Self::ImportOutsideModule => "Cannot use import statement outside a module",
            Self::InvalidCoverInitializedName => "Invalid shorthand property initializer",
            Self::InvalidDestructuringTarget => "Invalid destructuring assignment target",
            Self::InvalidEscapedMetaProperty => "'%' must not contain escaped characters",
            Self::InvalidEscapedReservedWord => "Keyword must not contain escaped characters",
            Self::InvalidHexEscapeSequence => "Invalid hexadecimal escape sequence",
            Self::InvalidLhsInAssignment => "Invalid left-hand side in assignment",
            Self::InvalidLhsInFor => "Invalid left-hand side in for-loop",
            Self::InvalidLhsInPostfixOp => "Invalid left-hand side expression in postfix operation",
            Self::InvalidLhsInPrefixOp => "Invalid left-hand side expression in prefix operation",
            Self::InvalidModuleExportName => {
                "Invalid module export name: contains unpaired surrogate"
            }
            Self::InvalidOrUnexpectedToken => "Invalid or unexpected token",
            Self::InvalidPrivateFieldResolution => {
                "Private field '%' must be declared in an enclosing class"
            }
            Self::InvalidPropertyBindingPattern => "Illegal property in declaration context",
            Self::InvalidRestAssignmentPattern => {
                "`...` must be followed by an assignable reference in assignment contexts"
            }
            Self::InvalidRestBindingPattern => {
                "`...` must be followed by an identifier in declaration contexts"
            }
            Self::InvalidUnicodeEscapeSequence => "Invalid Unicode escape sequence",
            Self::InvalidUsingInForInLoop => "Invalid 'using' in for-in loop",
            Self::LabelRedeclaration => "Label '%' has already been declared",
            Self::LabelledFunctionDeclaration => {
                "Labelled function declaration not allowed as the body of a control flow structure"
            }
            Self::LetInLexicalBinding => "let is disallowed as a lexically bound name",
            Self::MalformedArrowFunParamList => "Malformed arrow function parameter list",
            Self::MalformedRegExp => "Invalid regular expression: /%/%: %",
            Self::MalformedRegExpFlags => "Invalid regular expression flags",
            Self::MissingFunctionName => "Function statements require a function name",
            Self::ModuleExportNameWithoutFromClause => {
                "String literal module export names must be followed by a 'from' clause"
            }
            Self::ModuleExportUndefined => "Export '%' is not defined in module",
            Self::MultipleDefaultsInSwitch => "More than one default clause in switch statement",
            Self::NewlineAfterThrow => "Illegal newline after throw",
            Self::NoCatchOrFinally => "Missing catch or finally after try",
            Self::NoIterationStatement => {
                "Illegal continue statement: no surrounding iteration statement"
            }
            Self::OptionalChainingNoNew => "Invalid optional chain from new expression",
            Self::OptionalChainingNoSuper => "Invalid optional chain from super property",
            Self::OptionalChainingNoTemplate => "Invalid tagged template on optional chain",
            Self::ParamAfterRest => "Rest parameter must be last formal parameter",
            Self::ParamDupe => "Duplicate parameter name not allowed in this context",
            Self::RestDefaultInitializer => "Rest parameter may not have a default initializer",
            Self::SingleFunctionLiteral => "Single function literal required",
            Self::SloppyFunction => {
                "In non-strict mode code, functions can only be declared at top level, inside a block, or as the \
                 body of an if statement."
            }
            Self::StaticPrototype => "Classes may not have a static property named 'prototype'",
            Self::Strict8Or9Escape => "\\8 and \\9 are not allowed in strict mode.",
            Self::StrictDecimalWithLeadingZero => {
                "Decimals with leading zeros are not allowed in strict mode."
            }
            Self::StrictDelete => "Delete of an unqualified identifier in strict mode.",
            Self::StrictEvalArguments => "Unexpected eval or arguments in strict mode",
            Self::StrictFunction => {
                "In strict mode code, functions can only be declared at top level or inside a block."
            }
            Self::StrictOctalEscape => "Octal escape sequences are not allowed in strict mode.",
            Self::StrictOctalLiteral => "Octal literals are not allowed in strict mode.",
            Self::StrictWith => "Strict mode code may not include a with statement",
            Self::Template8Or9Escape => "\\8 and \\9 are not allowed in template strings.",
            Self::TemplateOctalLiteral => {
                "Octal escape sequences are not allowed in template strings."
            }
            Self::TooManyArguments => "Too many arguments in function call (only 65525 allowed)",
            Self::TooManyParameters => {
                "Too many parameters in function definition (only 65534 allowed)"
            }
            Self::TrailingNumericSeparator => {
                "Numeric separators are not allowed at the end of numeric literals"
            }
            Self::UndefinedUnicodeCodePoint => "Undefined Unicode code-point",
            Self::UnexpectedEOS => "Unexpected end of input",
            Self::UnexpectedEndOfArgString => "Unexpected end of arg string",
            Self::UnexpectedLexicalDeclaration => {
                "Lexical declaration cannot appear in a single-statement context"
            }
            Self::UnexpectedNewTarget => "new.target expression is not allowed here",
            Self::UnexpectedPrivateField => "Unexpected private field",
            Self::UnexpectedReserved => "Unexpected reserved word",
            Self::UnexpectedStrictReserved => "Unexpected strict mode reserved word",
            Self::UnexpectedSuper => "'super' keyword unexpected here",
            Self::UnexpectedTemplateString => "Unexpected template string",
            Self::UnexpectedToken => "Unexpected token '%'",
            Self::UnexpectedTokenIdentifier => "Unexpected identifier '%'",
            Self::UnexpectedTokenNumber => "Unexpected number",
            Self::UnexpectedTokenRegExp => "Unexpected regular expression",
            Self::UnexpectedTokenString => "Unexpected string",
            Self::UnexpectedTokenUnaryExponentiation => {
                "Unary operator used immediately before exponentiation expression. Parenthesis must be used to \
                 disambiguate operator precedence"
            }
            Self::UnknownLabel => "Undefined label '%'",
            Self::UnterminatedArgList => "missing ) after argument list",
            Self::UnterminatedRegExp => "Invalid regular expression: missing /",
            Self::UnterminatedTemplateExpr => "Missing } in template expression",
            Self::VarRedeclaration => "Identifier '%' has already been declared",
            Self::YieldInParameter => "Yield expression not allowed in formal parameter",
            Self::ZeroDigitNumericSeparator => "Numeric separator can not be used after leading 0.",
            Self::TooDeeplyNested => "Too deeply nested",
        }
    }

    /// The template with its arguments in place of its `%`s, in order.
    ///
    /// A `%` without an argument left stays as is.
    #[must_use]
    pub fn format(self, args: &[&str]) -> String {
        let template = self.template();
        let quoted = args.iter().map(|arg| arg.len().min(QUOTED_LENGTH + 32));
        let mut out = String::with_capacity(template.len() + quoted.sum::<usize>());
        let mut args = args.iter();
        for c in template.chars() {
            if c == '%'
                && let Some(arg) = args.next()
            {
                quote(&mut out, arg);
            } else {
                out.push(c);
            }
        }
        out
    }
}

/// The most bytes of one argument a message quotes whole.
///
/// A name or a pattern may be as long as a string, and the message must still fit in one, so a
/// longer argument keeps only its two ends.
pub const QUOTED_LENGTH: usize = 1 << 16;

/// Appends `arg` to a message, its middle cut past [`QUOTED_LENGTH`].
pub fn quote(out: &mut String, arg: &str) {
    if arg.len() <= QUOTED_LENGTH {
        out.push_str(arg);
        return;
    }
    let head = arg.floor_char_boundary(QUOTED_LENGTH / 2);
    let tail = arg.ceil_char_boundary(arg.len() - QUOTED_LENGTH / 2);
    out.push_str(&arg[..head]);
    out.push_str("...<omitted>...");
    out.push_str(&arg[tail..]);
}

impl From<Message> for String {
    fn from(message: Message) -> Self {
        message.template().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_take_the_places_of_the_percent_signs() {
        assert_eq!(
            Message::UnexpectedToken.format(&[";"]),
            "Unexpected token ';'"
        );
        assert_eq!(
            Message::MalformedRegExp.format(&["(", "u", "Unterminated group"]),
            "Invalid regular expression: /(/u: Unterminated group"
        );
        assert_eq!(
            String::from(Message::UnexpectedEOS),
            "Unexpected end of input"
        );
    }
}

// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Classes.
//!
//! A class body is strict, its `extends` clause and computed keys included. A `#x` may be used
//! before its declaration and in a nested class, so references are resolved when a body closes,
//! and undeclared ones are passed to the enclosing class.

use crate::ast::{Class, FuncFlags, Node, NodeId, PropKind};
use crate::atom::Atom;
use crate::message::Message;
use crate::token::{Kind, Span};

use super::func::{MethodKindTag, MethodShape};
use super::{Ctx, Parser};

impl Parser<'_> {
    /// `class C { … }` as a statement.
    pub(super) fn parse_class_declaration(&mut self) -> NodeId {
        self.parse_class(true)
    }

    /// `class { … }` as an expression.
    pub(super) fn parse_class_expression(&mut self) -> NodeId {
        self.parse_class(false)
    }

    fn parse_class(&mut self, declaration: bool) -> NodeId {
        let start = self.cur.span().start;
        self.expect(Kind::Class);

        // Strict from here, the name and the heritage clause included.
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::STRICT);

        let (name, name_span) = if self.at(Kind::Ident) && !self.at(Kind::Extends) {
            // The name is read as the enclosing code reads names, then strict-reserved words,
            // `eval` and `arguments` are refused.
            self.ctx = outer;
            let (name, span) = self.parse_binding_identifier();
            self.ctx = self.ctx.with(Ctx::STRICT);
            if !outer.has(Ctx::STRICT) {
                if name.is_strict_reserved_word() || name == Atom::YIELD {
                    self.error(span, Message::UnexpectedStrictReserved);
                } else if matches!(name, Atom::EVAL | Atom::ARGUMENTS) {
                    self.error(span, Message::StrictEvalArguments);
                }
            }
            (name, span)
        } else {
            // A declaration's name is read whatever is there.
            if declaration && !self.ctx.has(Ctx::DEFAULT) {
                self.unexpected();
            }
            (Atom::EMPTY, Span::new(start, start))
        };

        let super_class = if self.eat(Kind::Extends) {
            // `extends` takes only a `LeftHandSideExpression`, so a conditional does not parse, and
            // an arrow's `=>` is found where the body's `{` belongs.
            self.parse_lhs_expression(true)
        } else {
            NodeId::NONE
        };
        let derived = super_class.is_some();

        // The class scope, around its body but not its heritage, binds its own name immutably for
        // the methods and initializers.
        self.resolver.open(crate::scope::ScopeKind::Class, true);
        self.resolver
            .declare(name, crate::scope::BindingKind::ClassSelf, name_span);
        self.expect(Kind::LBrace);
        self.private_stack
            .push((self.private_refs.len(), rustc_hash::FxHashMap::default()));
        let outer_implicit = std::mem::take(&mut self.class_implicit);
        let was_class_body = self.ctx;
        self.ctx = self.ctx.with(Ctx::CLASS_BODY);

        let members = self.list_mark();
        let mut constructor_span: Option<Span> = None;
        while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
            if self.eat(Kind::Semi) {
                continue;
            }
            let before = self.cur.span().start;
            let member = self.parse_class_element(derived, &mut constructor_span);
            self.list.push(member);
            if self.cur.span().start <= before && !self.at(Kind::Eof) {
                self.bump();
            }
        }
        self.ctx = was_class_body;
        self.expect(Kind::RBrace);
        self.close_private_scope();
        self.resolver.close();
        self.ctx = outer;
        // A class declared twice is reported from its `class` to its end.
        if declaration {
            self.resolver.declare(
                name,
                crate::scope::BindingKind::Class,
                Span::new(start, self.prev.end),
            );
        }

        let span = Span::new(start, self.prev.end);
        let body = self.finish_list(members);
        let implicit = std::mem::replace(&mut self.class_implicit, outer_implicit);
        let class = Class {
            name,
            name_span,
            super_class,
            body,
            span,
            declaration,
            implicit,
        };
        let class_id = self.ast.push_class(class);
        self.ast.push(Node::Class(class_id), span)
    }

    /// One member of a class body.
    fn parse_class_element(
        &mut self,
        derived: bool,
        constructor_span: &mut Option<Span>,
    ) -> NodeId {
        let start = self.cur.span().start;

        // `static` is a modifier unless the next token shows it is the member's name.
        let is_static = self.at_contextual(Atom::STATIC) && {
            let next = self.peek();
            !matches!(
                next.kind(),
                Kind::LParen | Kind::Eq | Kind::Semi | Kind::RBrace
            )
        };
        if is_static {
            self.bump();
            if self.at(Kind::LBrace) {
                return self.parse_static_block(start);
            }
        }
        // `static` belongs to the class element, not the method, so `F.f.toString()` is `f() {}`,
        // as [[SourceText]] is the MethodDefinition's.
        let member_start = self.cur.span().start;

        let shape = self.peek_method_shape().unwrap_or_default();
        let (key_token, key_word) = (self.cur, self.cur_atom());
        let (key, computed, key_atom, is_private) = self.parse_class_element_name();

        if self.at(Kind::LParen) {
            return self.parse_class_method(
                start,
                member_start,
                key,
                computed,
                key_atom,
                is_private,
                is_static,
                shape,
                derived,
                constructor_span,
            );
        }

        // Not a method, so a field. It cannot have a method's modifiers, and a `:` or `,` after the
        // name belongs to an object literal.
        if shape.async_ || shape.generator || shape.kind.is_some() {
            self.unexpected();
        } else if self.at(Kind::Colon) || self.at(Kind::Comma) {
            self.unexpected_token(key_token, key_word);
        }
        self.parse_class_field(start, key, computed, key_atom, is_private, is_static)
    }

    /// `#x` or any property name.
    fn parse_class_element_name(&mut self) -> (NodeId, bool, Atom, bool) {
        if self.at(Kind::PrivateIdent) {
            let atom = self.cur_atom();
            let span = self.bump().span();
            let node = self.ast.push(Node::PrivateName(atom), span);
            return (node, false, atom, true);
        }
        let (key, computed, atom) = self.parse_property_key();
        (key, computed, atom, false)
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::fn_params_excessive_bools,
        reason = "a class member's parsed head is its key, its modifiers and where it started"
    )]
    fn parse_class_method(
        &mut self,
        start: u32,
        member_start: u32,
        key: NodeId,
        computed: bool,
        key_atom: Atom,
        is_private: bool,
        is_static: bool,
        shape: MethodShape,
        derived: bool,
        constructor_span: &mut Option<Span>,
    ) -> NodeId {
        let named = !computed && !is_private;
        let is_constructor = named && !is_static && key_atom == Atom::CONSTRUCTOR;

        // The method name is checked at the name.
        if is_private && key_atom == Atom::CONSTRUCTOR {
            self.error_at_node(key, Message::ConstructorIsPrivate);
        } else if is_static && named && key_atom == Atom::PROTOTYPE {
            self.error_at_node(key, Message::StaticPrototype);
        } else if is_constructor {
            let modifier = if shape.generator {
                Some(Message::ConstructorIsGenerator)
            } else if shape.async_ {
                Some(Message::ConstructorIsAsync)
            } else {
                shape.kind.map(|_| Message::ConstructorIsAccessor)
            };
            if let Some(message) = modifier {
                self.error_at_node(key, message);
            } else if constructor_span.is_some() {
                self.error_at_node(key, Message::DuplicateConstructor);
            } else {
                *constructor_span = Some(self.ast.span(key));
            }
        }

        let outer = self.ctx;
        self.ctx = self
            .ctx
            .with(Ctx::SUPER_PROPERTY)
            .set(Ctx::SUPER_CALL, is_constructor && derived);
        let method_shape = if is_constructor {
            MethodShape::default()
        } else {
            shape
        };
        // A private method's `name` includes its hash, `this.#m.name` being `"#m"`, which the bare
        // atom lacks.
        let named = if is_private {
            let text = self.lexer.interner().resolve(key_atom).to_string();
            self.lexer.interner_mut().intern(&format!("#{text}"))
        } else {
            key_atom
        };
        let func = self.parse_method_with_shape(named, member_start, method_shape);
        // A private member is declared once read, at the last token read.
        if is_private {
            self.declare_private(key_atom, self.prev, shape.kind, is_static);
        }
        if is_constructor && let Node::Function(func_id) = self.ast.node(func) {
            self.ast
                .func_mut(func_id)
                .flags
                .insert(FuncFlags::CONSTRUCTOR);
        }
        self.ctx = outer;

        let kind = match shape.kind {
            Some(MethodKindTag::Get) => PropKind::Get,
            Some(MethodKindTag::Set) => PropKind::Set,
            None => PropKind::Method,
        };
        let span = Span::new(start, self.prev.end);
        self.ast.push(
            Node::MethodDef {
                key,
                value: func,
                kind,
                is_static,
                computed,
            },
            span,
        )
    }

    fn parse_class_field(
        &mut self,
        start: u32,
        key: NodeId,
        computed: bool,
        key_atom: Atom,
        is_private: bool,
        is_static: bool,
    ) -> NodeId {
        // The field name is checked at the name.
        let named = !computed && !is_private;
        if is_static && named && key_atom == Atom::PROTOTYPE {
            self.error_at_node(key, Message::StaticPrototype);
        } else if !computed && key_atom == Atom::CONSTRUCTOR {
            self.error_at_node(key, Message::ConstructorClassField);
        }
        let value = if self.eat(Kind::Eq) {
            let outer = self.ctx;
            // A field initializer is its own function-like scope, where `arguments` is banned,
            // `super.x` works, and `await` and `yield` are never operators.
            self.ctx = self
                .ctx
                .with(Ctx::CLASS_FIELD)
                .with(Ctx::SUPER_PROPERTY)
                .with(Ctx::ALLOW_IN)
                .with(Ctx::NEW_TARGET)
                .without(Ctx::YIELD)
                .without(Ctx::AWAIT)
                .without(Ctx::ALLOW_RETURN);
            // A body of its own, as the compiler compiles it.
            self.resolver.enter_field();
            let expr = self.parse_assignment();
            let settled = self.settle_body();
            self.note_field_implicit(settled, is_static);
            self.ctx = outer;
            expr
        } else {
            NodeId::NONE
        };
        self.semicolon();
        if is_private {
            self.declare_private(key_atom, self.prev, None, is_static);
        }
        let span = Span::new(start, self.prev.end);
        self.ast.push(
            Node::PropertyDef {
                key,
                value,
                is_static,
                computed,
            },
            span,
        )
    }

    /// `static { … }`.
    fn parse_static_block(&mut self, start: u32) -> NodeId {
        self.expect(Kind::LBrace);
        let outer = self.ctx;
        self.ctx = self
            .ctx
            .with(Ctx::CLASS_FIELD)
            .with(Ctx::STATIC_BLOCK)
            .with(Ctx::SUPER_PROPERTY)
            .with(Ctx::ALLOW_IN)
            .with(Ctx::NEW_TARGET)
            .without(Ctx::YIELD)
            .without(Ctx::AWAIT)
            .without(Ctx::ALLOW_RETURN)
            .without(Ctx::ITERATION)
            .without(Ctx::SWITCH)
            .without(Ctx::MODULE_TOP)
            .without(Ctx::SCRIPT_TOP);
        // A label outside the class cannot be the target of a `break` in here.
        let outer_labels = std::mem::take(&mut self.labels);
        let outer_label_set = std::mem::take(&mut self.label_set);
        self.resolver.enter_field();
        let stmts = self.list_mark();
        let tree = self.ast.mark();
        while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
            let before = self.cur.span().start;
            let stmt = self.parse_statement_list_item();
            self.list.push(stmt);
            self.statement_read(tree);
            if self.cur.span().start <= before && !self.at(Kind::Eof) {
                self.bump();
            }
        }
        let settled = self.settle_body();
        self.note_field_implicit(settled, true);
        self.ctx = outer;
        self.labels = outer_labels;
        self.label_set = outer_label_set;
        self.expect(Kind::RBrace);
        let list = self.finish_list(stmts);
        self.ast
            .push(Node::StaticBlock(list), Span::new(start, self.prev.end))
    }

    /// Records what a field initializer or `static` block captures.
    ///
    /// The implicit bindings an arrow in it captured, or all of them for a direct `eval`.
    fn note_field_implicit(&mut self, settled: crate::scope::Settled, is_static: bool) {
        let bits = if settled
            .flags
            .intersects(FuncFlags::USES_DIRECT_EVAL.union(FuncFlags::ENCLOSES_EVAL))
        {
            crate::ast::FieldImplicit::ALL
        } else {
            self.ast
                .names(settled.captured)
                .iter()
                .fold(0, |bits, &name| bits | crate::ast::implicit_field_bit(name))
        };
        if is_static {
            self.class_implicit.statics |= bits;
        } else {
            self.class_implicit.instance |= bits;
        }
    }

    /// Records that this class body declares `#name`.
    ///
    /// Only a getter and setter pair may repeat a name, both static or both not. A declaration past
    /// the stopping point does not count ([`Parser::stopped_before`]).
    fn declare_private(
        &mut self,
        atom: Atom,
        span: Span,
        accessor: Option<MethodKindTag>,
        is_static: bool,
    ) {
        if self.stopped_before(span.start) {
            return;
        }
        let Some((_, declared)) = self.private_stack.last_mut() else {
            return;
        };
        let uses = declared.entry(atom).or_default();
        let clash = match accessor {
            Some(MethodKindTag::Get) => {
                let clash = uses.other
                    || uses.getter.is_some()
                    || uses.setter.is_some_and(|s| s != is_static);
                uses.getter = Some(is_static);
                clash
            }
            Some(MethodKindTag::Set) => {
                let clash = uses.other
                    || uses.setter.is_some()
                    || uses.getter.is_some_and(|s| s != is_static);
                uses.setter = Some(is_static);
                clash
            }
            None => {
                let clash = uses.other || uses.getter.is_some() || uses.setter.is_some();
                uses.other = true;
                clash
            }
        };
        if clash {
            let name = format!("#{}", self.word(atom));
            self.error_with(span, Message::VarRedeclaration, &name);
        }
    }

    /// Records a reference to a private name, as the compiler binds it, its text after a `#`, so a
    /// function's free names show which private names its body reaches.
    pub(super) fn mention_private(&mut self, atom: Atom) {
        let text = self.lexer.interner().resolve(atom).to_string();
        let hashed = self.lexer.interner_mut().intern(&format!("#{text}"));
        self.resolver.mention(hashed);
    }

    /// Closes a class body and resolves the private references made in it.
    fn close_private_scope(&mut self) {
        let Some((mark, declared)) = self.private_stack.pop() else {
            return;
        };
        // References this body declares are settled. The rest belong to an enclosing class and stay
        // for it to resolve.
        let mut kept = Vec::with_capacity(self.private_refs.len() - mark);
        for entry in self.private_refs.drain(mark..) {
            if !declared.contains_key(&entry.0) {
                kept.push(entry);
            }
        }
        self.private_refs.extend(kept);
    }

    /// Reports every private reference no class declared, at its place.
    ///
    /// See [`Parser::private_refs`].
    pub(super) fn finish_private_names(&mut self) {
        let unresolved = std::mem::take(&mut self.private_refs);
        for (atom, span) in unresolved {
            let name = format!("#{}", self.word(atom));
            self.error_with(span, Message::InvalidPrivateFieldResolution, &name);
        }
    }
}

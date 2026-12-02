// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! JSON's direct data path and the observable operations that must use the general path.

use rockjumper::Engine;

fn check(source: &str) {
    for stress in [0, 1] {
        let mut engine = Engine::new();
        engine.stress_gc(stress);
        assert_eq!(
            engine.eval_to_string(source).expect("the program runs"),
            "true",
            "GC stress {stress}: {source}"
        );
    }
}

#[test]
fn records_preserve_property_order_omissions_and_unicode() {
    check(
        r#"
        var record = {z: undefined, 8: 'eight', a: 'café日本😀', 2: 'two', end: true};
        record[Symbol('ignored')] = 9;
        Object.defineProperty(record, 'hidden', {get() {throw 1;}});
        Object.freeze(record);
        var expected = '{"2":"two","8":"eight","a":"café日本😀","end":true}';
        var text = JSON.stringify([record, record, [undefined, null, Symbol(), -0, NaN, Infinity]]);
        text === '[' + expected + ',' + expected + ',[null,null,null,0,null,null]]'
    "#,
    );
    check(
        r#"
        var value = {'\ud800': '\udfff', paired: '\ud83d\ude00', control: '\u0000\t\n"\\'};
        var text = JSON.stringify(value);
        text === '{"\\ud800":"\\udfff","paired":"😀","control":"\\u0000\\t\\n\\"\\\\"}'
    "#,
    );
}

#[test]
fn strings_names_and_integers_of_every_short_length_are_written_whole() {
    // Each length a short copy has its own arm for, a string as a value and as a name, and the
    // int32 edges.
    check(
        r#"
        var ok = true;
        for (var n = 0; n <= 40; n++) {
            var text = '';
            for (var i = 0; i < n; i++) text += String.fromCharCode(97 + (i * 7) % 26);
            var record = {};
            record[text] = text;
            ok = ok && JSON.stringify([text, record]) === '["' + text + '",{"' + text + '":"' + text + '"}]';
        }
        var edges = [0, 7, -7, 99, 100, -100, 2147483647, -2147483648, 1000000000, -999999999];
        ok && JSON.stringify(edges) === '[' + edges.map(String).join(',') + ']'
    "#,
    );
}

#[test]
fn fallback_calls_getters_and_hooks_once_in_order() {
    check(
        r#"
        var events = [];
        var child = Object.create({get toJSON() {
            events.push('lookup');
            return function(key) { events.push(key); return {result: 7}; };
        }});
        var root = {plain: {value: 1}, get child() { events.push('get'); return child; }};
        var text = JSON.stringify(root);
        text === '{"plain":{"value":1},"child":{"result":7}}' && events.join(',') === 'get,lookup,child'
    "#,
    );
    check(
        r#"
        var calls = [];
        var prototype = new Proxy({}, {get(target, key, receiver) {
            calls.push(String(key)); return undefined;
        }});
        var root = {first: {x: 1}, last: Object.assign(Object.create(prototype), {y: 2})};
        JSON.stringify(root) === '{"first":{"x":1},"last":{"y":2}}' && calls.join(',') === 'toJSON'
    "#,
    );
}

#[test]
fn array_holes_and_sparse_descriptors_keep_normal_lookup() {
    check(
        r#"
        var reads = 0;
        var prototype = Object.create(Array.prototype, {1: {get() {reads++; return 9;}}});
        var array = [1, , 3];
        Object.setPrototypeOf(array, prototype);
        var sparse = [4, 5];
        Object.defineProperty(sparse, '0', {get() {reads++; return 6;}});
        JSON.stringify({array, sparse}) === '{"array":[1,9,3],"sparse":[6,5]}' && reads === 2
    "#,
    );
}

#[test]
fn a_run_of_doubles_is_written_from_its_words_and_a_hole_reads_the_prototype() {
    check(
        r#"
        var doubles = [1.5, -0, NaN, Infinity, 2.25, 1e21, 0.1 + 0.2];
        var holey = [1.5, , 3.5];
        var reads = 0;
        Object.setPrototypeOf(holey, Object.create(Array.prototype, {1: {get() {reads++; return 2.5;}}}));
        JSON.stringify({doubles, holey, nested: [[0.5], [1.25, 2.75]]}) ===
            '{"doubles":[1.5,0,null,null,2.25,1e+21,0.30000000000000004],' +
            '"holey":[1.5,2.5,3.5],"nested":[[0.5],[1.25,2.75]]}' && reads === 1
    "#,
    );
}

#[test]
fn plans_do_not_survive_prototype_or_descriptor_changes() {
    check(
        r#"
        function Record(x) { this.x = x; }
        var a = new Record(1), b = new Record(2);
        var before = JSON.stringify([a, b]);
        Record.prototype.toJSON = function(key) { return key + ':' + this.x; };
        var after = JSON.stringify([a, b]);
        delete Record.prototype.toJSON;
        Object.defineProperty(a, 'x', {get() {return 9;}});
        before === '[{"x":1},{"x":2}]' && after === '["0:1","1:2"]'
            && JSON.stringify([a, b]) === '[{"x":9},{"x":2}]'
    "#,
    );
    // Plans are kept from one call to the next, a hook arriving at the end of every chain is seen.
    check(
        r#"
        var o = {p: 1};
        var before = JSON.stringify(o);
        Object.prototype.toJSON = function() { return 'hooked'; };
        var after = JSON.stringify(o);
        delete Object.prototype.toJSON;
        before === '{"p":1}' && after === '"hooked"' && JSON.stringify(o) === '{"p":1}'
    "#,
    );
}

#[test]
fn replacers_raw_values_wrappers_and_cycles_keep_their_semantics() {
    check(
        r#"
        var visited = [];
        var text = JSON.stringify({a: 1, b: [2]}, function(key, value) {
            visited.push(key); return typeof value === 'number' ? value + 1 : value;
        }, 2);
        var raw = JSON.stringify({plain: {x: 1}, raw: JSON.rawJSON('1e1000'), boxed: new Number(3)});
        var skipped = JSON.stringify({a: function() {}, b: undefined, c: Symbol(), d: 4});
        var cycle = {a: 1}; cycle.self = cycle;
        var circular = false, bigint = false;
        try { JSON.stringify(cycle); } catch (e) { circular = e instanceof TypeError; }
        try { JSON.stringify({plain: 1, big: 1n}); } catch (e) { bigint = e instanceof TypeError; }
        visited.join(',') === ',a,b,0' && text === '{\n  "a": 2,\n  "b": [\n    3\n  ]\n}'
            && raw === '{"plain":{"x":1},"raw":1e1000,"boxed":3}'
            && skipped === '{"d":4}' && circular && bigint
    "#,
    );
}

#[test]
fn decimal_spelling_agrees_across_conversion_and_json_paths() {
    check(
        r"
        var values = [-0, 5e-324, -5e-324, 1e-6, 1e-7, 1e20, 1e21,
            1000000000000000128, 1.7976931348623157e308, NaN, Infinity, -Infinity];
        var expected = ['0', '5e-324', '-5e-324', '0.000001', '1e-7',
            '100000000000000000000', '1e+21', '1000000000000000100',
            '1.7976931348623157e+308', 'NaN', 'Infinity', '-Infinity'];
        var ok = true;
        for (var i = 0; i < values.length; i++) {
            var value = values[i];
            ok = ok && String(value) === expected[i] && `${value}` === expected[i]
                && value.toString() === expected[i] && value.toString(10) === expected[i]
                && value.toPrecision() === expected[i];
        }
        var json = '[' + expected.slice(0, 9).join(',') + ',null,null,null]';
        ok && JSON.stringify(values) === json
            && JSON.stringify(values, function(key, value) { return value; }) === json
    ",
    );
}

#[test]
fn parsing_preserves_duplicate_keys_indices_and_fresh_object_layouts() {
    check(
        r#"
        var text = '[{"a":1,"b":2,"\\u0061":3,"2":"two","0":"zero",'
            + '"4294967294":4,"4294967295":5,"__proto__":{"own":true}},'
            + '{"a":"changed","b":null,"a":[7]},'
            + '{"b":false,"a":{"nested":8},"later":"new"}]';
        var values = JSON.parse(text);
        var first = values[0];
        var descriptor = Object.getOwnPropertyDescriptor(first, 'a');
        Object.keys(first).join('|') === '0|2|4294967294|a|b|4294967295|__proto__'
            && Object.getPrototypeOf(first) === Object.prototype
            && first.__proto__.own === true && first.a === 3
            && descriptor.writable && descriptor.enumerable && descriptor.configurable
            && values[1].a[0] === 7 && values[1].b === null
            && Object.keys(values[2]).join('|') === 'b|a|later'
            && values[2].a.nested === 8
    "#,
    );
    check(
        r#"
        var fields = [];
        for (var i = 0; i < 400; i++) fields.push('"field' + i + '":"value' + i + '"');
        fields.push('"field0":"last"');
        var values = JSON.parse('[{' + fields.join(',') + '},{' + fields.join(',') + '}]');
        var ok = values[0] !== values[1] && Object.keys(values[0]).length === 400;
        for (var i = 0; i < 400; i++) {
            var expected = i ? 'value' + i : 'last';
            ok = ok && values[0]['field' + i] === expected && values[1]['field' + i] === expected;
        }
        values[0].field1 = 'modified';
        ok && values[1].field1 === 'value1'
    "#,
    );
}

#[test]
fn expected_members_carry_from_one_document_to_the_next_only_where_spelled_alike() {
    // The second document meets layouts the first made, with names that start like, end like, are
    // escaped like or are wider than the ones expected, each must be read as written.
    check(
        r#"
        var first = JSON.parse('[{"title":"a","completed":false,"id":1},{"title":"b","completed":true,"id":2}]');
        var second = JSON.parse('[{"title":"c","completed":true,"id":3},{"titl":"d","completed":0},'
            + '{"title2":"e"},{"titlé":"f"},{"t\\u0069tle":"g","completed":null},{"title":"h","日本":1}]');
        var third = JSON.parse('{"title":"i","completed":"x","id":4.5}');
        first[1].completed === true && second[0].title === 'c' && second[0].id === 3
            && Object.keys(second[1]).join('|') === 'titl|completed' && second[1].completed === 0
            && Object.keys(second[2]).join('|') === 'title2'
            && Object.keys(second[3]).join('|') === 'titlé'
            && second[4].title === 'g' && second[4].completed === null
            && second[5]['日本'] === 1
            && third.completed === 'x' && third.id === 4.5 && first[0].completed === false
    "#,
    );
}

#[test]
fn parsing_retains_unpaired_surrogates_and_exact_reviver_sources() {
    check(
        r#"
        var lone = '\ud800', low = '\udfff';
        var source = '{"' + lone + '":"' + low + '","again":"' + low
            + '","escaped":"\\udfff","pair":"😀","name":"café日本"}';
        var seen = [];
        var value = JSON.parse(source, function(key, value, context) {
            if (typeof value === 'string') seen.push(context.source);
            return value;
        });
        var rawText = '"' + lone + '"';
        var raw = JSON.rawJSON(rawText);
        Object.keys(value)[0] === lone && value[lone] === low
            && value.again === low && value.escaped === low && value.pair.length === 2
            && value.name === 'café日本'
            && seen[0] === '"' + low + '"' && seen[1] === seen[0]
            && seen[2] === '"\\udfff"' && seen[3] === '"😀"'
            && raw.rawJSON === rawText && JSON.stringify(raw) === rawText
    "#,
    );
    check(
        r#"
        var seen = [];
        var values = JSON.parse('{"a":1,"b":2,"a":1.0}', function(key, value, context) {
            if (key) seen.push(key + ':' + context.source);
            return value;
        });
        seen.join('|') === 'a:1.0|b:2' && values.a === 1 && values.b === 2
    "#,
    );
}

#[test]
fn parsing_validates_escapes_and_whitespace_before_reusing_strings() {
    check(
        r#"
        var valid = JSON.parse('["quote\\\"","back\\\\slash","\\/","\\b\\f\\n\\r\\t",'
            + '"\\u0041","A","\\uD83D\\uDE00","😀"]');
        var ok = valid[0] === 'quote"' && valid[1] === 'back\\slash' && valid[2] === '/'
            && valid[3] === '\b\f\n\r\t' && valid[4] === valid[5] && valid[6] === valid[7];
        var invalid = ['"\\u+123"', '"\\u-123"', '"\\u12"', '"\\u1x00"', '"\\q"',
            '"line\nfeed"', '["same","same",]', '{"a":1,}', '\u00a0null', '01', '1.', '1e+'];
        for (var i = 0; i < invalid.length; i++) {
            var rejected = false;
            try { JSON.parse(invalid[i]); } catch (error) { rejected = error instanceof SyntaxError; }
            ok = ok && rejected;
        }
        ok
    "#,
    );
}

#[test]
fn malformed_documents_are_refused_in_v8s_words() {
    // A document for each message, with position, line and column, CRLF one break, and unexpected
    // tokens quoted from every side, one split inside a pair.
    check(
        r#"
        var cases = [
            ['', 'Unexpected end of JSON input'],
            ['tru', 'Unexpected end of JSON input'],
            ['01', 'Unexpected number in JSON at position 1 (line 1 column 2)'],
            ['nul"', 'Unexpected string in JSON at position 3 (line 1 column 4)'],
            ['"abc', 'Unterminated string in JSON at position 4 (line 1 column 5)'],
            ['{a}', "Expected property name or '}' in JSON at position 1 (line 1 column 2)"],
            ['[1 2]', "Expected ',' or ']' after array element in JSON at position 3 (line 1 column 4)"],
            ['{"a":1 "b":2}', "Expected ',' or '}' after property value in JSON at position 7 (line 1 column 8)"],
            ['{"a":1,}', 'Expected double-quoted property name in JSON at position 7 (line 1 column 8)'],
            ['{"a" 1}', "Expected ':' after property name in JSON at position 5 (line 1 column 6)"],
            ['1e+', 'Exponent part is missing a number in JSON at position 3 (line 1 column 4)'],
            ['1.a', 'Unterminated fractional number in JSON at position 2 (line 1 column 3)'],
            ['-', 'No number after minus sign in JSON at position 1 (line 1 column 2)'],
            ['1 2', 'Unexpected non-whitespace character after JSON at position 2 (line 1 column 3)'],
            ['"\\q"', 'Bad escaped character in JSON at position 2 (line 1 column 3)'],
            ['"a\nb"', 'Bad control character in string literal in JSON at position 2 (line 1 column 3)'],
            ['"\\u12"', 'Bad Unicode escape in JSON at position 5 (line 1 column 6)'],
            ['{\r\n\r\n7:1}', "Expected property name or '}' in JSON at position 5 (line 3 column 1)"],
            ['undefined', '"undefined" is not valid JSON'],
            ['[1,]', 'Unexpected token \']\', "[1,]" is not valid JSON'],
            ['abcdefghijklmnopqrstuvwxyz', 'Unexpected token \'a\', "abcdefghij"... is not valid JSON'],
            ['[1, 2, 3, 4, 5, , 7, 8, 9, 10]', 'Unexpected token \',\', ..." 3, 4, 5, , 7, 8, 9,"... is not valid JSON'],
            ['[1, 2, 3, 4, 5, 6, 7, ]', 'Unexpected token \']\', ..." 5, 6, 7, ]" is not valid JSON'],
            ['["' + '😀'.repeat(8) + '", \ud800]',
                'Unexpected token \'\ud800\', ..."\ude00' + '😀'.repeat(3) + '", \ud800]" is not valid JSON'],
        ];
        var wrong = [];
        var said = function(run) {
            try { run(); return 'no error'; } catch (e) { return e.name + ': ' + e.message; }
        };
        for (var i = 0; i < cases.length; i++) {
            var text = cases[i][0];
            var message = said(function() { JSON.parse(text); });
            if (message !== 'SyntaxError: ' + cases[i][1]) wrong.push(JSON.stringify(text) + ' said ' + message);
        }
        var raw = [[' 1', 'Unexpected token \' \', " 1" is not valid JSON'], ['1 ', 'Invalid value for JSON.rawJSON'],
            ['{}', 'Unexpected token \'{\', "{}" is not valid JSON'], ['', 'Invalid value for JSON.rawJSON']];
        for (var i = 0; i < raw.length; i++) {
            var text = raw[i][0];
            var message = said(function() { JSON.rawJSON(text); });
            if (message !== 'SyntaxError: ' + raw[i][1]) wrong.push('raw ' + JSON.stringify(text) + ' said ' + message);
        }
        wrong.length === 0 || wrong.join('; ')
    "#,
    );
}

#[test]
fn indentation_preserves_code_units_including_a_split_surrogate_pair() {
    check(
        r"
        var gap = '123456789😀';
        var expected = '[\n123456789\ud83d0\n]';
        JSON.stringify([0], null, gap) === expected
            && JSON.stringify([0], null, '\ud800') === '[\n\ud8000\n]'
            && JSON.stringify([0], null, '😀') === '[\n😀0\n]'
    ",
    );
}

#[test]
fn callbacks_and_property_lists_preserve_surrogate_names() {
    check(
        r#"
        var key = '\ud800', value = {[key]: '\udfff'}, seen = [];
        var expected = '{"\\ud800":"\\udfff"}';
        var rewritten = JSON.stringify(value, function(name, item) {seen.push(name); return item;});
        var selected = JSON.stringify(value, [key, key]);
        var revived = [];
        JSON.parse(expected, function(name, item) {revived.push(name); return item;});
        rewritten === expected && selected === expected && seen[1] === key && revived[0] === key
    "#,
    );
    check(
        r#"
        var list = [new String('\ud800'), 1, '1'];
        Object.defineProperty(list, '1', {get() {
            list[0] = null;
            for (var i = 0; i < 100; i++) ({temporary: i});
            return 1;
        }});
        JSON.stringify({'\ud800': 2, 1: 3}, list) === '{"\\ud800":2,"1":3}'
    "#,
    );
}

#[test]
fn a_layout_that_goes_on_by_many_names_parses_each_under_its_own() {
    // Every object starts at one layout extended per name kind and remembered by its first two
    // units, read three times, met remembered and replaced.
    check(
        r#"
        var names = ["id", "method", "params", "result", "error", "ab1", "ab2", "ab", "a", "", "日本", "日", "idx"];
        var kinds = names.map(function (name, at) { var kind = {}; kind[name] = at; kind.tail = name; return kind; });
        var text = JSON.stringify(kinds.concat(kinds, kinds));
        var ok = true;
        for (var round = 0; round < 3; round++) {
            var parsed = JSON.parse(text);
            ok = ok && parsed.length === 3 * names.length;
            parsed.forEach(function (object, at) {
                var name = names[at % names.length];
                ok = ok && Object.keys(object).join("|") === name + "|tail"
                    && object[name] === at % names.length && object.tail === name;
            });
        }
        ok && JSON.stringify(JSON.parse(text)) === text
    "#,
    );
}

#[test]
fn documents_are_read_at_their_own_width_and_objects_of_a_kind_share_their_members() {
    // A UTF-16 document, escapes, numbers at the whole-number path's edges, and objects of one kind
    // in several member orders.
    check(
        r#"
        var wide = JSON.parse('[{"日本": "語", "a": 1}, {"日本": "x\\u00e9\\n", "a": 2}]');
        var numbers = JSON.parse('[0, -0, 123456789012345, -123456789012345, 1234567890123456789, 1.5e3, 2e-3, -1e400]');
        var kinds = JSON.parse('[{"x":1,"y":2},{"x":3,"y":4},{"y":5,"x":6},{"x":7},{"x":8,"y":9,"x":10},{"__proto__":11,"y":12}]');
        var utf16 = JSON.parse('"\\ud83d\\ude00' + 'é'.repeat(20) + '"');
        wide[0]['日本'] === '語' && wide[1]['日本'] === 'xé\n' && wide[1].a === 2
          && Object.is(numbers[1], -0) && numbers[2] === 123456789012345 && numbers[3] === -123456789012345
          && numbers[4] === 1234567890123456789 && numbers[5] === 1500 && numbers[6] === 0.002 && numbers[7] === -Infinity
          && JSON.stringify(kinds) === '[{"x":1,"y":2},{"x":3,"y":4},{"y":5,"x":6},{"x":7},{"x":10,"y":9},{"__proto__":11,"y":12}]'
          && Object.getPrototypeOf(kinds[5]) === Object.prototype
          && utf16.length === 22 && utf16.codePointAt(0) === 0x1f600
    "#,
    );
}

#[test]
fn a_circle_names_an_index_only_where_an_array_holds_the_step() {
    // A step is called `index N` where the holder is an array and `property 'N'` where it is an
    // object, even when the object's key is spelled as an index.
    check(
        r#"
        var object = {0: 0, 1: 1}, array = [0, 1];
        var viaObject = (k, v) => k === '1' ? object : v;
        var viaArray = (k, v) => k === '1' ? array : v;
        var closing = (holder, f) => { try { JSON.stringify(holder, f); } catch (e) { return e.message.split('\n').at(-1).trim(); } };
        closing(object, viaObject) === "--- property '1' closes the circle"
          && closing(array, viaObject) === "--- property '1' closes the circle"
          && closing(object, viaArray) === '--- index 1 closes the circle'
          && closing(array, viaArray) === '--- index 1 closes the circle'
    "#,
    );
}

#[test]
fn wide_documents_parse_as_narrow_ones_do() {
    check(
        r#"
        var todos = [];
        for (var i = 0; i < 50; i++) todos.push({title: '何かをする ' + i + ' "引用" \\ 改行\n', completed: i % 3 == 0, id: i});
        var text = JSON.stringify(todos);
        var back = JSON.parse(text);
        back.length === 50 && back[7].title === todos[7].title && back[49].id === 49
            && JSON.stringify(back) === text && JSON.parse('"日\\u0041本"') === '日A本'
        "#,
    );
}

#[test]
fn a_text_parsed_again_makes_new_values_the_same_way() {
    check(
        r#"
        var text = '{"list":[{"title":"日本","done":false,"id":1},{"title":"b","done":true,"id":2.5}],'
            + '"__proto__":{"own":1},"empty":{},"none":[],"deep":[1,[2,[3,{"x":null}]]]}';
        var results = [];
        for (var i = 0; i < 6; i++) {
            results.push(JSON.parse(text));
            var last = results[results.length - 1];
            last.list[0].title = 'changed'; last.list.push(9); last.extra = 1; delete last.empty;
            last.deep[1][1].push(4); last.__proto__.own = 2;
        }
        var ok = true;
        for (var i = 1; i < 6; i++) {
            var r = results[i], before = results[i - 1];
            ok = ok && r !== before && r.list !== before.list && r.list[0] !== before.list[0]
                && r.__proto__ !== before.__proto__ && r.deep[1][1] !== before.deep[1][1]
                && Object.keys(r).join('|') === 'list|__proto__|none|deep|extra'
                && Object.getPrototypeOf(r) === Object.prototype && r.__proto__.own === 2
                && r.list.length === 3 && r.list[1].id === 2.5 && r.list[0].title === 'changed'
                && Array.isArray(r.none) && r.none.length === 0 && r.deep[1][1].length === 3;
        }
        var fresh = JSON.parse(text);
        ok = ok && JSON.stringify(fresh) === text && Object.keys(fresh).join('|') === 'list|__proto__|empty|none|deep';
        var indexed = '{"0":"zero","a":[1]}';
        for (var i = 0; i < 4; i++) {
            var value = JSON.parse(indexed);
            ok = ok && value[0] === 'zero' && value.a[0] === 1 && Object.keys(value).join('|') === '0|a';
            value.a[0] = 5;
        }
        ok && JSON.parse('7') === 7 && JSON.parse('7') === 7 && JSON.parse(text, function(k, v) { return v; }).empty !== undefined
    "#,
    );
}

#[test]
fn a_document_held_outside_the_cage_parses_in_both_widths_and_with_a_reviver() {
    check(
        r"
        var rows = [];
        for (var i = 0; i < 20000; i++) rows.push({id: i, name: 'row' + i, ok: i % 3 === 0, at: i / 7});
        var text = JSON.stringify(rows);
        var parsed = JSON.parse(text);
        var wide = JSON.stringify(rows.map(function (row) { return {id: row.id, name: row.name + '日本'}; }));
        var widened = JSON.parse(wide);
        var revived = JSON.parse(text, function (key, value) { return key === 'ok' ? !value : value; });
        text.length > 1000000 && parsed.length === 20000 && parsed[19999].name === 'row19999'
            && parsed[700].at === 100 && parsed[3].ok === true && JSON.stringify(parsed) === text
            && widened[42].name === 'row42日本' && revived[3].ok === false && revived[4].ok === true
    ",
    );
}

#[test]
fn objects_of_more_kinds_than_the_expectations_hold_parse_as_written() {
    check(
        r"
        var kinds = [];
        for (var k = 0; k < 2000; k++) {
            var o = { id: k };
            o['key' + k] = k * 2;
            o[k % 2 ? 'odd' : 'even'] = 'x' + k;
            kinds.push(o);
        }
        var text = JSON.stringify(kinds);
        var ok = true;
        for (var round = 0; round < 2; round++) {
            var back = JSON.parse(text);
            for (var k = 0; k < 2000; k++) {
                var o = back[k], keys = Object.keys(o);
                ok = ok && keys.length === 3 && keys[0] === 'id' && o.id === k && o['key' + k] === k * 2
                    && o[k % 2 ? 'odd' : 'even'] === 'x' + k && !((k % 2 ? 'even' : 'odd') in o);
            }
        }
        ok
    ",
    );
}

#[test]
fn a_layout_that_goes_on_by_several_members_parses_each_as_written() {
    check(
        r"
        var names = ['value', 'values', 'error'];
        var items = [];
        for (var k = 0; k < 300; k++) {
            var o = { id: k };
            o[names[k % 3 === 2 && k % 5 ? 0 : k % 3]] = k;
            o.tail = k % 2 === 0;
            items.push(o);
        }
        var text = JSON.stringify(items);
        var back = JSON.parse(text), again = JSON.parse(text);
        var ok = JSON.stringify(back) === text && JSON.stringify(again) === text;
        for (var k = 0; k < 300; k++) {
            var keys = Object.keys(back[k]);
            ok = ok && keys.length === 3 && keys[0] === 'id' && keys[2] === 'tail'
                && back[k][names[k % 3 === 2 && k % 5 ? 0 : k % 3]] === k;
        }
        ok
    ",
    );
}

#[test]
fn a_cycle_or_a_member_left_out_deep_down_is_found_past_the_walked_path() {
    // The path is walked for its first levels and kept in a set below them, a deep value's members
    // written once, in place, and taken back where they produce nothing.
    check(
        r#"
        var ok = true;
        for (var depth of [3, 16, 17, 40]) {
            var root = {}, o = root;
            for (var i = 0; i < depth; i++) { o.n = {}; o = o.n; }
            o.back = root;
            try { JSON.stringify(root); ok = false; } catch (e) { ok = ok && e instanceof TypeError; }
            var array = [], a = array;
            for (var i = 0; i < depth; i++) { var b = []; a.push(b); a = b; }
            a.push(array);
            try { JSON.stringify(array); ok = false; } catch (e) { ok = ok && e instanceof TypeError; }
            var shared = { s: 1 }, top = { a: shared, b: shared };
            for (var i = 0; i < depth; i++) top = { n: top, m: shared, gone: undefined };
            ok = ok && JSON.parse(JSON.stringify(top)).m.s === 1 && !('gone' in JSON.parse(JSON.stringify(top)));
            var joined = [], j = joined;
            for (var i = 0; i < depth; i++) { var c = [i]; j.push(c); j = c; }
            j.push(joined);
            var expected = '0';
            for (var k = 1; k < depth; k++) expected += ',' + k;
            ok = ok && String(joined) === expected + ',';
        }
        ok = ok && JSON.stringify({ 'ä€': undefined, a: 1 }) === '{"a":1}'
            && JSON.stringify({ a: 1, b: undefined }, null, 2) === '{\n  "a": 1\n}';
        ok
    "#,
    );
}

#[test]
fn numbers_valued_as_they_are_read_are_the_numbers_their_text_says() {
    // Whole numbers and fractions of fifteen digits at most are valued digit by digit, the rest
    // from their text. Each has to be the number its text spells, `-0` and its kin included.
    check(
        r#"
        var texts = ['0', '-0', '7', '-7', '999999999', '1000000000', '-999999999', '2147483647',
            '2147483648', '-2147483648', '4294967296', '123456789012345', '1234567890123456',
            '12345678901234567890', '0.5', '-0.5', '0.0', '-0.0', '3.0', '1.5', '0.1', '0.2',
            '0.30000000000000004', '123456789.123456', '0.000001', '0.123456789012345',
            '1.2345678901234567', '9007199254740993', '9007199254740992.5', '1e3', '1E3', '1e-3',
            '-2.5e+2', '1.7976931348623157e308', '5e-324', '1e400', '0.000000000000000000001',
            '100000000000000000000.5', '4.35', '0.07', '1.005', '8.675', '123.456', '0e0', '-0e5'];
        var ok = true;
        for (var text of texts) {
            var alone = JSON.parse(text), held = JSON.parse('[' + text + ', ' + text + ' ]')[1];
            var member = JSON.parse('{"a":' + text + ',"b":' + text + '}').b;
            ok = ok && Object.is(alone, Number(text)) && Object.is(held, alone) && Object.is(member, alone);
        }
        var refused = ['01', '-01', '00', '-', '1.', '.5', '1e', '1e+', '+1', '0x10', '1.5.5', '--1'];
        for (var text of refused) {
            for (var written of [text, '[' + text + ']', '{"a":' + text + '}', '[1,' + text + ']']) {
                try { JSON.parse(written); ok = false; } catch (e) { ok = ok && e instanceof SyntaxError; }
            }
        }
        ok && Object.is(JSON.parse('[-0]')[0], -0) && Object.is(JSON.parse('{"a":-0.0}').a, -0)
            && JSON.parse('[01]'.replace('01', '10'))[0] === 10
    "#,
    );
}

#[test]
fn a_document_deeper_than_the_reader_calls_itself_parses_as_a_shallow_one() {
    // The reader calls itself for a container down to a depth and hands what lies deeper to the
    // one that keeps its own stack. Either reads the same document to the same value, and
    // refuses what is wrong deep down in the same words.
    check(
        r#"
        var ok = true;
        for (var depth of [1, 2, 63, 64, 65, 66, 130, 400]) {
            var text = '7', expected = 7;
            for (var d = 0; d < depth; d++) {
                text = d % 3 === 0 ? '[' + text + ',"s",1.5]'
                    : d % 3 === 1 ? '{"a":' + text + ',"b":[1,{"c":2}],"d":null}' : '[[' + text + ']]';
            }
            var value = JSON.parse(text);
            ok = ok && JSON.stringify(value) === text;
            var spaced = text.replace(/([\[\]{},:])/g, ' $1\n ');
            ok = ok && JSON.stringify(JSON.parse(spaced)) === text;
            for (var broken of [text.replace('7', '7 8'), text.replace('7', ''), text.replace('7', '{"x":}'),
                text.replace('7', '[1,]'), text.replace('7', '{"x":1,}'), text.slice(0, text.length - 1)]) {
                try { JSON.parse(broken); ok = false; } catch (e) { ok = ok && e instanceof SyntaxError; }
            }
        }
        var deep = '';
        for (var i = 0; i < 70; i++) deep += '[';
        try { JSON.parse(deep + '1 2'); ok = false; } catch (e) {
            ok = ok && e.message === "Expected ',' or ']' after array element in JSON at position 72 (line 1 column 73)";
        }
        try { JSON.parse('[[[{"a":[1,{"b":tru}]}]]]'); ok = false; } catch (e) {
            ok = ok && e.message === 'Unexpected token \'}\', ..."1,{"b":tru}]}]]]" is not valid JSON';
        }
        ok
    "#,
    );
}

#[test]
fn short_values_met_again_are_the_strings_they_spell() {
    // A document of some size keeps its short string values by their bytes. Values of every
    // length up to past the kept one, alike but for one byte, are each the string written.
    check(
        r"
        var values = [];
        for (var length = 0; length <= 20; length++) {
            for (var variant = 0; variant < 4; variant++) {
                var s = '';
                for (var i = 0; i < length; i++) s += 'abcdefghijklmnopqrstuvwxyz'[(i * 7 + variant) % 26];
                values.push(s);
                if (length > 0) {
                    values.push(s.slice(0, length - 1) + 'é');
                    values.push('ÿ' + s.slice(1));
                    values.push(s.slice(0, length >> 1) + ' ' + s.slice((length >> 1) + 1));
                }
            }
        }
        var rows = [];
        for (var round = 0; round < 3; round++) {
            for (var at = 0; at < values.length; at++) {
                rows.push(values[at]);
                rows.push({ v: values[(at * 5 + round) % values.length], w: [values[at], 'x'] });
            }
        }
        var text = JSON.stringify(rows), back = JSON.parse(text), ok = back.length === rows.length;
        for (var at = 0; at < rows.length; at++) {
            ok = ok && (typeof rows[at] === 'string'
                ? back[at] === rows[at] && back[at].length === rows[at].length
                : back[at].v === rows[at].v && back[at].w[0] === rows[at].w[0] && back[at].w[1] === 'x');
        }
        var wide = JSON.parse(JSON.stringify(rows.concat(['日本', '日', 'ab', '日本']))), last = wide.length - 1;
        ok && wide[last] === '日本' && wide[last - 1] === 'ab' && wide[last - 2] === '日' && wide[0] === ''
    ",
    );
}

#[test]
fn leaves_and_containers_side_by_side_parse_as_written_however_spaced() {
    // An object's and an array's members are read in one loop each, a name the layout expects
    // with its colon right behind it the short way and every other the long way.
    check(
        r#"
        var rows = [];
        for (var i = 0; i < 40; i++) {
            rows.push({ id: i, name: 'n' + i, score: i / 8, on: i % 2 === 0, none: null,
                tags: ['t' + (i % 3), 'u', i], meta: { a: i, b: [i, i + 0.5, [i]], c: {} },
                w0: 0, w1: '1', w2: [2], w3: { three: 3 }, w4: -4.25, w5: [], last: 'z' });
        }
        var compact = JSON.stringify(rows), ok = true;
        for (var indent of [undefined, 1, '\t', '  \n\r']) {
            var text = JSON.stringify(rows, null, indent);
            for (var round = 0; round < 3; round++) ok = ok && JSON.stringify(JSON.parse(text)) === compact;
        }
        var spaced = compact.replace(/:/g, ' : ').replace(/,/g, ' , ');
        ok = ok && JSON.stringify(JSON.parse(spaced)) === compact;
        var other = JSON.parse('[{"id":1,"name":2},{"id":1,"other":2},{"name":1,"id":2},{"id":1,"name":2,"id":3}]');
        ok && Object.keys(other[1]).join() === 'id,other' && Object.keys(other[2]).join() === 'name,id'
            && other[3].id === 3 && Object.keys(other[3]).join() === 'id,name'
            && JSON.parse('{"a":1,"a":{"b":2},"a":[3]}').a[0] === 3
    "#,
    );
}

#[test]
fn indented_text_of_plain_data_is_the_general_path_s() {
    check(
        r#"
        var cases = [
            [1], [], {}, {a: 1}, {a: {b: 1, c: []}, d: {}}, [[], [[]], [1, [2, [3]]]],
            {u: undefined, f() {}, s: Symbol(), n: null, x: 1}, {u: undefined},
            [undefined, function () {}, Symbol()], [1.5, 2.25, -0, NaN, Infinity],
            {0: 'a', 1: 'b', k: 'v'}, {1: undefined, k: 1}, {nested: {deep: {deeper: [1, {z: 'q'}]}}},
            'str', 42, null, true, {s: 'quo"te\n'}, [new Number(3), new String('w')],
            Array.from({length: 3}, (_, i) => ({id: i, t: [i]})),
        ];
        var gaps = [2, 10, '\t', '--', '\u00e9', '\u2028x', new Number(3), new String(' ')];
        var same = true;
        for (var gap of gaps) {
            for (var value of cases) {
                var fast = JSON.stringify(value, null, gap);
                var general = JSON.stringify(value, (key, item) => item, gap);
                if (fast !== general) same = false;
            }
        }
        same
            && JSON.stringify({a: [1, {b: 2}], c: {}, d: []}, null, 2)
                === '{\n  "a": [\n    1,\n    {\n      "b": 2\n    }\n  ],\n  "c": {},\n  "d": []\n}'
            && JSON.stringify([1.5, 2], null, '\t') === '[\n\t1.5,\n\t2\n]'
            && JSON.stringify({u: undefined, v: 1}, null, 1) === '{\n "v": 1\n}'
    "#,
    );
}

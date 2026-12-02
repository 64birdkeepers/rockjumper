function integerChoice(value, choose) {
    var first = choose ? value * 2 : 0;
    return first + value * 3;
}
function integerStore(value, choose) {
    var result = 0;
    result = choose ? value * 2 : 0;
    return result;
}
function integerNested(value, choose) {
    return integerChoice(value, choose) + integerChoice(value, choose);
}
for (var integerWarm = 0; integerWarm < 800; integerWarm++) {
    integerChoice(2, !!(integerWarm & 1));
    integerStore(2, !!(integerWarm & 1));
    integerNested(2, !!(integerWarm & 1));
}
if (!Object.is(integerChoice(-0, true), -0) || !Object.is(integerChoice(-0, false), 0))
    throw Error('conditional local lost zero sign');
if (!Object.is(integerStore(-0, true), -0) || !Object.is(integerStore(-0, false), 0))
    throw Error('assigned local lost zero sign');
if (!Object.is(integerNested(-0, true), -0) || !Object.is(integerNested(-0, false), 0))
    throw Error('nested local lost zero sign');
if (!Number.isNaN(integerChoice(NaN, false)) || integerChoice(1.25, true) !== 6.25
    || integerChoice(2147483647, true) !== 10737418235 || integerStore(Infinity, true) !== Infinity)
    throw Error('non-integer local');
var integerHits = 0;
var integerCoercible = {valueOf: function () { return ++integerHits; }};
if (integerChoice(integerCoercible, true) !== 8 || integerHits !== 2)
    throw Error('coercions replayed at local write');
var integerLocalZeroResult = 'integer local zero ok';

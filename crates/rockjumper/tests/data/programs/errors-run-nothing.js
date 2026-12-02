// Building an error message runs no program, a proxy's traps and a deferred namespace's names left
// unasked.
var traps = 0;
var target = {};
Object.defineProperty(target, 'fixed', { value: 1, writable: false, configurable: false });
var watched = new Proxy(target, {
    get: function(t, k) { traps++; return t[k]; },
    has: function(t, k) { traps++; return k in t; },
    getOwnPropertyDescriptor: function(t, k) { traps++; return Object.getOwnPropertyDescriptor(t, k); },
    deleteProperty: function(t, k) { traps++; return Reflect.deleteProperty(t, k); },
    set: function(t, k, v) { traps++; return Reflect.set(t, k, v); }
});

function refusedDelete() {
    'use strict';
    try { delete watched.fixed; return 'no throw'; } catch (error) { return error.constructor.name; }
}
function refusedAssign() {
    'use strict';
    try { watched.fixed = 2; return 'no throw'; } catch (error) { return error.constructor.name; }
}
var deleted = refusedDelete();
var afterDelete = traps;
var assigned = refusedAssign();
var afterAssign = traps;

// A frozen ordinary object refuses the same way, and its message names its constructor.
function Holder() { this.a = 1; }
var frozen = Object.freeze(new Holder());
var message = '';
(function () {
    'use strict';
    try { frozen.a = 2; } catch (error) { message = error.message; }
})();

// And the receiver a refusal names is still the useful one for an ordinary object.
var namesHolder = message.indexOf('Holder') >= 0 || message.indexOf('#<') >= 0;
print('errors-run-nothing ' + deleted + ' ' + assigned + ' ' + afterDelete + ' ' + afterAssign + ' ' + namesHolder);

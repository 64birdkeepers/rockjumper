// Update a persistent record and consume the fields written earlier in the step.
// The record's final state and accumulated energy both contribute to the result.
function advance(state, acceleration) {
    state.vx = (state.vx + acceleration) * 0.5;
    state.vy = (state.vy - acceleration) * 0.5;
    state.x = state.x * 0.5 + state.vx;
    state.y = state.y * 0.5 + state.vy;
    state.energy = state.vx * state.vx + state.vy * state.vy;
    return state.x + state.y + state.energy;
}
var state = {x: 3, y: 4, vx: 1, vy: 2, energy: 0};
var total = 0;
for (var i = 0; i < 2000000; i++) total += advance(state, (i & 7) - 3);
print('field-flow ' + total.toFixed(6) + ' ' + state.energy.toFixed(6));

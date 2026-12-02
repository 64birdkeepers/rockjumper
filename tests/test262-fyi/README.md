# test262-fyi

test262 through the runner of [test262.fyi](https://test262.fyi), for the engine of this repository.
`data` is the upstream repository as a submodule, MIT licensed and unchanged. `engine/` is how the
harness runs rockjumper, and `local.js` runs it.

```sh
git submodule update --init tests/test262-fyi/data
node tests/test262-fyi/local.js
```

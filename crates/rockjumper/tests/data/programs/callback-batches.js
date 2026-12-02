'use strict';
// Small invoice batches priced, filtered and totalled by callbacks capturing each invocation's
// policy values.
var BATCH_COUNT = 40000;
var BATCH_SIZE = 24;
var SOURCE_BATCH_COUNT = 64;
var sourceBatches = [];
for (var sourceIndex = 0; sourceIndex < SOURCE_BATCH_COUNT; sourceIndex++) {
  var records = [];
  for (var rowIndex = 0; rowIndex < BATCH_SIZE; rowIndex++) {
    var id = sourceIndex * BATCH_SIZE + rowIndex;
    records.push({
      id: id,
      channel: id % 4,
      unitPrice: 100 + (id * 37) % 1901,
      quantity: 1 + id % 5
    });
  }
  sourceBatches.push(records);
}

function processBatch(records, batchIndex) {
  var rate = 1 + batchIndex % 5;
  var discount = batchIndex % 11;
  var handling = batchIndex % 17;
  var suspendedChannel = batchIndex % 4;
  var rebate = batchIndex % 7;
  var priced = records.map(function (record) {
    return {
      id: record.id,
      channel: record.channel,
      amount: (record.unitPrice * rate - discount) * record.quantity + handling
    };
  });
  var payable = priced.filter(function (line) {
    return line.channel !== suspendedChannel;
  });
  return payable.reduce(function (total, line) {
    return total + line.amount - rebate;
  }, 0);
}

// An independent scalar reference rebuilt from the row number, skipping excluded rows, to check the
// callback pipeline.
function referenceChecksum(batchCount) {
  var checksum = 0;
  for (var batchIndex = 0; batchIndex < batchCount; batchIndex++) {
    var firstId = (batchIndex % SOURCE_BATCH_COUNT) * BATCH_SIZE;
    for (var rowIndex = 0; rowIndex < BATCH_SIZE; rowIndex++) {
      var id = firstId + rowIndex;
      if (id % 4 === batchIndex % 4) continue;
      var price = (37 * id) % 1901 + 100;
      var quantity = id % 5 + 1;
      var line = price * (batchIndex % 5 + 1) * quantity;
      line -= (batchIndex % 11) * quantity;
      line += batchIndex % 17;
      line -= batchIndex % 7;
      checksum += line;
    }
  }
  return checksum;
}

var checksum = 0;
for (var batchIndex = 0; batchIndex < BATCH_COUNT; batchIndex++) {
  checksum += processBatch(sourceBatches[batchIndex % SOURCE_BATCH_COUNT], batchIndex);
}
var expected = referenceChecksum(BATCH_COUNT);
if (checksum !== expected) {
  throw new Error('callback-batches checksum mismatch: ' + checksum + ' !== ' + expected);
}
print('callback-batches ' + checksum);

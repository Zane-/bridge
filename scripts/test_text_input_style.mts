import assert from 'node:assert/strict';
import test from 'node:test';

import { splitSingleLineTextInputStyle } from '../app/src/lib/text-input-style.ts';

test('strips lineHeight and separates box layout from text styles for single-line inputs', () => {
  const { containerStyle, textStyle } = splitSingleLineTextInputStyle({
    flex: 1,
    minHeight: 44,
    paddingHorizontal: 12,
    paddingVertical: 8,
    backgroundColor: '#0c111d',
    borderRadius: 10,
    borderWidth: 1,
    borderColor: '#1f2a40',
    color: '#f8fafc',
    fontSize: 14,
    lineHeight: 20,
    fontWeight: '500',
    fontFamily: 'Menlo',
  });

  assert.equal('lineHeight' in textStyle, false);
  assert.equal('lineHeight' in containerStyle, false);
  assert.deepEqual(textStyle, {
    color: '#f8fafc',
    fontSize: 14,
    fontWeight: '500',
    fontFamily: 'Menlo',
  });
  assert.deepEqual(containerStyle, {
    flex: 1,
    minHeight: 44,
    paddingHorizontal: 12,
    paddingVertical: 8,
    backgroundColor: '#0c111d',
    borderRadius: 10,
    borderWidth: 1,
    borderColor: '#1f2a40',
  });
});

test('handles empty or undefined style safely', () => {
  assert.deepEqual(splitSingleLineTextInputStyle(undefined), {
    containerStyle: {},
    textStyle: {},
  });
  assert.deepEqual(splitSingleLineTextInputStyle({ color: undefined, fontSize: 13 }), {
    containerStyle: {},
    textStyle: { fontSize: 13 },
  });
});

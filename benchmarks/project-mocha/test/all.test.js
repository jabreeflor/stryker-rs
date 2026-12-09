import assert from 'node:assert/strict';
import { add, subtract, multiply, divide, clamp, factorial, isPrime } from '../src/math.js';
import { normalize, hasPrefix, hasSuffix, isEmail, truncate, countWords } from '../src/strings.js';
import { sumArray, filterPositive, hasAnyNegative, allEven, classifyScore, getNestedName } from '../src/collections.js';

describe('math', () => {
  it('adds and subtracts', () => {
    assert.equal(add(2, 3), 5);
    assert.equal(subtract(10, 4), 6);
  });
  it('multiplies and divides', () => {
    assert.equal(multiply(3, 4), 12);
    assert.equal(divide(10, 2), 5);
    assert.throws(() => divide(1, 0), /Division by zero/);
  });
  it('clamps values', () => {
    assert.equal(clamp(5, 0, 10), 5);
    assert.equal(clamp(-2, 0, 10), 0);
    assert.equal(clamp(15, 0, 10), 10);
    assert.equal(clamp(0, 0, 10), 0);
    assert.equal(clamp(10, 0, 10), 10);
  });
  it('computes factorial and primes', () => {
    assert.equal(factorial(0), 1);
    assert.equal(factorial(5), 120);
    assert.throws(() => factorial(-1));
    assert.equal(isPrime(1), false);
    assert.equal(isPrime(2), true);
    assert.equal(isPrime(9), false);
    assert.equal(isPrime(13), true);
  });
});

describe('strings', () => {
  it('normalizes and checks prefixes/suffixes', () => {
    assert.equal(normalize('  Hello World  '), 'hello world');
    assert.equal(hasPrefix('foobar', 'foo'), true);
    assert.equal(hasPrefix('foobar', 'bar'), false);
    assert.equal(hasSuffix('foobar', 'bar'), true);
    assert.equal(hasSuffix('foobar', 'foo'), false);
  });
  it('validates emails', () => {
    assert.equal(isEmail('alice@example.com'), true);
    assert.equal(isEmail('not-an-email'), false);
    assert.equal(isEmail('alice@example'), false);
  });
  it('truncates and counts words', () => {
    assert.equal(truncate('hello', 5), 'hello');
    assert.equal(truncate('hello world', 5), 'hello...');
    assert.equal(countWords(''), 0);
    assert.equal(countWords('   '), 0);
    assert.equal(countWords('one two   three'), 3);
  });
});

describe('collections', () => {
  it('sums and filters arrays', () => {
    assert.equal(sumArray([1, 2, 3, 4]), 10);
    assert.equal(sumArray([]), 0);
    assert.deepEqual(filterPositive([-2, 0, 3, 5]), [3, 5]);
    assert.equal(hasAnyNegative([1, -1, 2]), true);
    assert.equal(hasAnyNegative([0, 1, 2]), false);
    assert.equal(allEven([2, 4, 6]), true);
    assert.equal(allEven([2, 3, 6]), false);
  });
  it('classifies scores and gets nested names', () => {
    assert.equal(classifyScore(95), 'A');
    assert.equal(classifyScore(90), 'A');
    assert.equal(classifyScore(80), 'B');
    assert.equal(classifyScore(70), 'C');
    assert.equal(classifyScore(50), 'F');
    assert.equal(getNestedName({ profile: { name: 'Ada' } }), 'Ada');
    assert.equal(getNestedName({}), 'anonymous');
    assert.equal(getNestedName(null), 'anonymous');
  });
});

export function sumArray(nums) {
  let total = 0;
  for (let i = 0; i < nums.length; i++) {
    total += nums[i];
  }
  return total;
}

export function filterPositive(nums) {
  return nums.filter((n) => n > 0);
}

export function hasAnyNegative(nums) {
  return nums.some((n) => n < 0);
}

export function allEven(nums) {
  return nums.every((n) => n % 2 === 0);
}

export function classifyScore(score) {
  switch (true) {
    case score >= 90:
      return 'A';
    case score >= 80:
      return 'B';
    case score >= 70:
      return 'C';
    default:
      return 'F';
  }
}

export function getNestedName(user) {
  return user?.profile?.name ?? 'anonymous';
}

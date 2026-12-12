// The SWC plugin removes this call before Jest runs the file.
function log() {
  console.log('removed by the SWC plugin');
}

test('next/jest applies the SWC plugin', () => {
  const spy = jest.spyOn(console, 'log');
  log();
  expect(spy).not.toHaveBeenCalled();
});

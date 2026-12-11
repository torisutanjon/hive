import js from '@eslint/js';
import tseslint from 'typescript-eslint';

export default [
  { ignores: ['node_modules', 'dist', 'rust/target'] },
  js.configs.recommended,
  ...tseslint.configs.strict,
];

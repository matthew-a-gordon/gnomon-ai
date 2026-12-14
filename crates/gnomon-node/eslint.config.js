'use strict'

// ESLint checks one thing in the tests: a test that expects a failure says
// which one (CODING_STANDARDS.md, ADR-0027). No rule set is loaded.

// `assert.throws` or `assert.rejects`.
const EXPECTS_A_FAILURE =
  "CallExpression[callee.object.name='assert'][callee.property.name=/^(throws|rejects)$/]"

module.exports = [
  {
    files: ['tests/**/*.js'],
    languageOptions: { sourceType: 'commonjs' },
    rules: {
      'no-restricted-syntax': [
        'error',
        {
          // With no second argument any error passes. node:assert reads a
          // string there as the failure message, so any error passes it too.
          selector: [
            `${EXPECTS_A_FAILURE}[arguments.length<2]`,
            `${EXPECTS_A_FAILURE}[arguments.1.type='Literal'][arguments.1.value=type(string)]`,
            `${EXPECTS_A_FAILURE}[arguments.1.type='TemplateLiteral']`,
          ].join(', '),
          message: "Assert the error's code or class, or any error passes.",
        },
      ],
    },
  },
]

use base64::engine::{GeneralPurpose, general_purpose};
use rhai::plugin::*;
use rhai::{Engine, Module};
use rhai::{export_module, exported_module};

pub struct RhaiBase64 {}

impl RhaiBase64 {
    pub fn register(engine: &mut Engine) {
        engine.register_type_with_name::<Base64Alphabet>("Base64Alphabet");
        engine.register_static_module("Base64", exported_module!(rhai_base64_module).into());
    }
}

/// An RFC 4648 Base64 alphabet, with or without padding.
#[derive(Clone, Copy)]
pub enum Base64Alphabet {
    Standard,
    StandardNoPad,
    UrlSafe,
    UrlSafeNoPad,
}

impl Base64Alphabet {
    fn engine(self) -> &'static GeneralPurpose {
        match self {
            Self::Standard => &general_purpose::STANDARD,
            Self::StandardNoPad => &general_purpose::STANDARD_NO_PAD,
            Self::UrlSafe => &general_purpose::URL_SAFE,
            Self::UrlSafeNoPad => &general_purpose::URL_SAFE_NO_PAD,
        }
    }
}

// Rhai's #[export_module] macro generates code that uses unwrap internally
#[allow(clippy::unwrap_used)]
#[export_module]
mod rhai_base64_module {
    use base64::Engine as _;
    use rhai::ImmutableString;

    use super::Base64Alphabet;

    pub const STANDARD: Base64Alphabet = Base64Alphabet::Standard;
    pub const STANDARD_NO_PAD: Base64Alphabet = Base64Alphabet::StandardNoPad;
    pub const URL_SAFE: Base64Alphabet = Base64Alphabet::UrlSafe;
    pub const URL_SAFE_NO_PAD: Base64Alphabet = Base64Alphabet::UrlSafeNoPad;

    #[rhai_fn(name = "encode")]
    pub(crate) fn encode_standard(input: ImmutableString) -> String {
        encode(input, STANDARD)
    }

    pub(crate) fn encode(input: ImmutableString, alphabet: Base64Alphabet) -> String {
        alphabet.engine().encode(input.as_bytes())
    }

    #[rhai_fn(name = "decode", return_raw)]
    pub(crate) fn decode_standard(input: ImmutableString) -> Result<String, Box<EvalAltResult>> {
        decode(input, STANDARD)
    }

    #[rhai_fn(return_raw)]
    pub(crate) fn decode(
        input: ImmutableString,
        alphabet: Base64Alphabet,
    ) -> Result<String, Box<EvalAltResult>> {
        let bytes = alphabet
            .engine()
            .decode(input.as_bytes())
            .map_err(|err| format!("invalid Base64 input: {err}"))?;
        String::from_utf8(bytes)
            .map_err(|err| format!("decoded Base64 is not valid UTF-8: {err}").into())
    }
}

#[cfg(test)]
mod tests {
    use rhai::{Engine, EvalAltResult, FuncArgs, Scope};

    use crate::functions::RhaiBase64;

    fn run_rhai_script<T: Clone + Send + Sync + 'static>(
        script: &str,
        args: impl FuncArgs,
    ) -> Result<T, Box<EvalAltResult>> {
        let mut engine = Engine::new();
        let mut scope = Scope::new();

        RhaiBase64::register(&mut engine);

        let ast = engine.compile(script).expect("Script should have compiled");
        engine
            .run_ast_with_scope(&mut scope, &ast)
            .expect("Script should be able to run with AST");

        engine.call_fn::<T>(&mut scope, &ast, "test", args)
    }

    #[test]
    fn encode_should_use_standard_alphabet_by_default() {
        let result = run_rhai_script::<String>(
            r#"fn test() {
                return Base64::encode("<<???>>");
            }"#,
            (),
        )
        .expect("Should not error");

        assert_eq!(result, "PDw/Pz8+Pg==");
    }

    #[test]
    fn encode_should_omit_padding_with_standard_no_pad() {
        let result = run_rhai_script::<String>(
            r#"fn test() {
                return Base64::encode("<<???>>", Base64::STANDARD_NO_PAD);
            }"#,
            (),
        )
        .expect("Should not error");

        assert_eq!(result, "PDw/Pz8+Pg");
    }

    #[test]
    fn encode_should_use_url_safe_characters_with_url_safe() {
        let result = run_rhai_script::<String>(
            r#"fn test() {
                return Base64::encode("<<???>>", Base64::URL_SAFE);
            }"#,
            (),
        )
        .expect("Should not error");

        assert_eq!(result, "PDw_Pz8-Pg==");
    }

    #[test]
    fn encode_should_omit_padding_with_url_safe_no_pad() {
        let result = run_rhai_script::<String>(
            r#"fn test() {
                return Base64::encode("<<???>>", Base64::URL_SAFE_NO_PAD);
            }"#,
            (),
        )
        .expect("Should not error");

        assert_eq!(result, "PDw_Pz8-Pg");
    }

    #[test]
    fn decode_should_use_standard_alphabet_by_default() {
        let result = run_rhai_script::<String>(
            r#"fn test() {
                return Base64::decode("YWxpY2UgYW5kIGJvYg==");
            }"#,
            (),
        )
        .expect("Should not error");

        assert_eq!(result, "alice and bob");
    }

    #[test]
    fn decode_should_accept_jwt_segment_with_url_safe_no_pad() {
        let result = run_rhai_script::<String>(
            r#"fn test() {
                return Base64::decode("eyJzdWIiOiIxMjM0NTY3ODkwIn0", Base64::URL_SAFE_NO_PAD);
            }"#,
            (),
        )
        .expect("Should not error");

        assert_eq!(result, r#"{"sub":"1234567890"}"#);
    }

    #[test]
    fn decode_should_throw_when_input_does_not_match_alphabet() {
        let result = run_rhai_script::<String>(
            r#"fn test() {
                return Base64::decode("PDw_Pz8-Pg==");
            }"#,
            (),
        );

        let err = result.expect_err("Should error");
        assert!(
            err.to_string().contains("invalid Base64 input"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn decode_should_throw_when_decoded_bytes_are_not_utf8() {
        let result = run_rhai_script::<String>(
            r#"fn test() {
                return Base64::decode("/w==");
            }"#,
            (),
        );

        let err = result.expect_err("Should error");
        assert!(
            err.to_string()
                .contains("decoded Base64 is not valid UTF-8"),
            "unexpected error: {err}"
        );
    }
}

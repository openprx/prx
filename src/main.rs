#![warn(clippy::pedantic, clippy::all)]
// Intentional user-facing terminal output in the CLI entrypoint.
#![allow(clippy::print_stdout, clippy::print_stderr, clippy::assigning_clones)]
#![allow(clippy::bool_to_int_with_if, clippy::case_sensitive_file_extension_comparisons)]
#![allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
#![allow(clippy::cast_lossless, clippy::cast_precision_loss, clippy::unnecessary_cast)]
#![allow(clippy::collapsible_if, clippy::default_trait_access, clippy::derivable_impls)]
#![allow(clippy::doc_markdown, clippy::doc_link_with_quotes, clippy::enum_variant_names)]
#![allow(clippy::field_reassign_with_default, clippy::float_cmp, clippy::format_collect)]
#![allow(clippy::format_push_string, clippy::get_first, clippy::ignored_unit_patterns)]
#![allow(clippy::implicit_clone, clippy::if_not_else, clippy::items_after_test_module)]
#![allow(clippy::items_after_statements, clippy::large_futures, clippy::large_stack_frames)]
#![allow(clippy::map_unwrap_or, clippy::manual_contains, clippy::manual_let_else)]
#![allow(clippy::manual_is_multiple_of, clippy::manual_pattern_char_comparison)]
#![allow(clippy::manual_string_new, clippy::match_same_arms)]
#![allow(clippy::match_wildcard_for_single_variants, clippy::missing_errors_doc)]
#![allow(clippy::missing_panics_doc, clippy::module_name_repetitions)]
#![allow(clippy::must_use_candidate, clippy::needless_borrow)]
#![allow(clippy::needless_borrows_for_generic_args, clippy::needless_continue)]
#![allow(clippy::needless_lifetimes, clippy::needless_return)]
#![allow(clippy::needless_pass_by_value, clippy::needless_raw_string_hashes)]
#![allow(clippy::needless_update, clippy::overly_complex_bool_expr)]
#![allow(clippy::question_mark, clippy::ref_option)]
#![allow(clippy::redundant_closure, clippy::redundant_closure_for_method_calls)]
#![allow(clippy::return_self_not_must_use, clippy::semicolon_if_nothing_returned)]
#![allow(clippy::similar_names, clippy::single_match_else)]
#![allow(clippy::should_implement_trait, clippy::struct_excessive_bools)]
#![allow(clippy::struct_field_names, clippy::too_many_arguments, clippy::too_many_lines)]
#![allow(clippy::type_complexity, clippy::uninlined_format_args, clippy::unwrap_or_default)]
#![allow(clippy::unused_self, clippy::bind_instead_of_map, clippy::clone_on_copy)]
#![allow(clippy::comparison_chain, clippy::elidable_lifetime_names)]
#![allow(clippy::assertions_on_constants, clippy::unnecessary_semicolon)]
#![allow(clippy::unnecessary_lazy_evaluations, clippy::unnecessary_literal_bound)]
#![allow(clippy::unnecessary_map_or, clippy::unnecessary_wraps)]
#![allow(clippy::excessive_nesting, clippy::single_option_map)]
#![allow(clippy::trait_duplication_in_bounds, clippy::too_long_first_doc_paragraph)]

#[path = "runtime/init_cli.rs"]
mod init_cli;
#[path = "runtime/manage_cli.rs"]
mod manage_cli;
#[path = "runtime/mode.rs"]
mod mode;

include!("main/cli.rs");
include!("main/dispatch.rs");
include!("main/auth.rs");

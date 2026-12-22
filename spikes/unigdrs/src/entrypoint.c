// Forwards routine registration to Rust (rextendr template).
void R_init_unigdrs_extendr(void *dll);
void register_extendr_panic_hook(void);

void R_init_unigdrs(void *dll) {
    register_extendr_panic_hook();
    R_init_unigdrs_extendr(dll);
}

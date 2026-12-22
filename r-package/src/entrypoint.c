// Required by R's build system: forwards routine registration to the Rust
// static library (extendr template). No project logic lives here.
void R_init_rplot_extendr(void *dll);
void register_extendr_panic_hook(void);

void R_init_rplot(void *dll) {
    register_extendr_panic_hook();
    R_init_rplot_extendr(dll);
}

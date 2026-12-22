# PLAN.md §5: show only finished frames, but let animation loops update.

plot_changed <- function(log, plot) {
  grep(sprintf("^PlotChanged %d ", plot), fake_log(log), value = TRUE)
}

busy_for <- function(secs) {
  sprintf("t0 <- Sys.time(); while (difftime(Sys.time(), t0, units = 'secs') < %s) NULL", secs)
}

test_that("a plot that pauses mid-draw while R computes is sent once, finished", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log)
  on.exit(stop_process(pid))
  out <- run_r(c(
    "options(device = rplot::rplot)",
    # Like ggplot: a new page, a pause while R computes, then the drawing.
    paste0("{ plot.new(); plot.window(0:1, 0:1); ", busy_for(0.3), "; points(0.5, 0.5) }"),
    "Sys.sleep(1)",
    "invisible(dev.off())",
    "cat('FINISHED\\n')"
  ), rt)
  expect_true(any(out == "FINISHED"), info = paste(out, collapse = "\n"))
  expect_length(plot_changed(log, 0), 1)
})

test_that("an animation loop with Sys.sleep sends every frame", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log)
  on.exit(stop_process(pid))
  out <- run_r(c(
    "options(device = rplot::rplot)",
    "for (i in 1:5) { plot(i, main = i); Sys.sleep(0.2) }",
    "Sys.sleep(0.5)",
    "invisible(dev.off())",
    "cat('FINISHED\\n')"
  ), rt)
  expect_true(any(out == "FINISHED"), info = paste(out, collapse = "\n"))
  for (p in 0:4) expect_length(plot_changed(log, p), 1)
})

test_that("a long computation after drawing still shows the plot, then the final frame", {
  rt <- new_runtime_dir()
  log <- tempfile()
  pid <- start_fake_viewer(rt, log)
  on.exit(stop_process(pid))
  out <- run_r(c(
    "options(device = rplot::rplot)",
    paste0("{ plot.new(); plot.window(0:1, 0:1); ", busy_for(1.5), "; points(0.5, 0.5) }"),
    "Sys.sleep(1)",
    "invisible(dev.off())",
    "cat('FINISHED\\n')"
  ), rt)
  expect_true(any(out == "FINISHED"), info = paste(out, collapse = "\n"))
  # One frame after the 500 ms fallback, one once the plot is finished.
  expect_length(plot_changed(log, 0), 2)
})

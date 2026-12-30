//! The built-in UA stylesheet — display defaults for HTML elements
//! (subset; written to exercise exactly the parser features we support).

pub const UA_STYLESHEET: &str = r#"
html { display: block; }
head, style, script, meta, link, title, noscript, template { display: none; }
div, section, article, header, footer, nav, main, aside, address, form,
fieldset, datalist, details, summary, dialog, blockquote, figure, figcaption,
ul, ol, li, dl, dt, dd, menu, dir, optgroup { display: block; }
/* A closed <select> draws its value through the engine's control text; its
   <option> children must not lay out inside it (they rendered stacked). */
option { display: none; }
body {
    display: block;
    margin: 8px;
    font-family: sans-serif;
    font-size: 16px;
    line-height: 1.15;
    color: black;
}
p, blockquote, figure, figcaption, address { display: block; margin: 1em 0; }
h1 { display: block; font-size: 32px; font-weight: bold; margin: 21.44px 0; }
h2 { display: block; font-size: 24px; font-weight: bold; margin: 19.92px 0; }
h3 { display: block; font-size: 18.72px; font-weight: bold; margin: 18.72px 0; }
h4 { display: block; font-size: 16px; font-weight: bold; margin: 21.44px 0; }
h5 { display: block; font-size: 13.28px; font-weight: bold; margin: 22.16px 0; }
h6 { display: block; font-size: 10.72px; font-weight: bold; margin: 24.96px 0; }
ul, ol { display: block; margin: 16px 0; padding-left: 40px; }
li { display: block; }
a { color: #0000EE; text-decoration: underline; cursor: pointer; }
b, strong { font-weight: bold; }
i, em, cite, dfn { font-style: italic; }
u, ins { text-decoration: underline; }
s, strike, del { text-decoration: line-through; }
code, kbd, samp, tt { font-family: monospace; }
pre { display: block; font-family: monospace; white-space: pre; margin: 13px 0; }
button, input, select, textarea { font-family: sans-serif; font-size: 13.33px; }
button { display: inline-block; cursor: pointer; }
input, textarea, select, progress { display: inline-block; }
img, svg, video, canvas { display: block; }
hr { display: block; margin: 8px auto; border: 1px solid #777; }
small { font-size: 13px; }
big { font-size: 17px; }
sub, sup { font-size: 12px; }
mark { background-color: #ffff00; color: black; }
details, summary { display: block; }
summary { cursor: pointer; }
progress { display: inline-block; }
center { display: block; text-align: center; }
[hidden] { display: none; }
input[type="checkbox"], input[type="radio"] { width: 14px; height: 14px; }
input[type="text"], input:not([type]), input[type="password"], input[type="email"],
input[type="search"], input[type="tel"], input[type="url"], input[type="number"] {
    min-width: 160px; min-height: 24px; background-color: white;
    border: 1px solid #999; padding: 2px 6px;
}
textarea { min-width: 200px; min-height: 56px; background-color: white;
    border: 1px solid #999; padding: 2px 6px; }
select { min-width: 100px; min-height: 24px; background-color: white;
    border: 1px solid #999; padding: 2px 6px; }
input[type="range"] { min-width: 120px; min-height: 20px; }
progress { width: 140px; height: 14px; }
"#;

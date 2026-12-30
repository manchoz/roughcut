# DSP_MATH.md — Closed-Form Mathematical Specification & Calibration Reference

**Project:** Rough/Cut (`roughcut` / `RC`)  
**Contract Reference:** `docs/SPECS.md` (v0.3.0-frozen), `docs/DISCOVERY_FLAVORS.md`, `docs/FEASIBILITY.md`  
**Precision Policy:** Audio sample buffers in `f32`; filter state integrators (`ic1eq`, `ic2eq`) and envelope accumulators in `f64`; zero commercial trademarks.

---

## 0. MATHEMATICAL PRIMITIVES & BUILDING BLOCKS

All DSP stages in `roughcut-core::dsp` are constructed from four deterministic, sample-rate-invariant building blocks.

### 0.1 Decibel & Linear Gain Conversions

$$
G_{\text{lin}}(G_{\text{dB}}) = 10^{G_{\text{dB}} / 20.0}, \qquad G_{\text{dB}}(x) = 20.0 \log_{10}\left(\max(|x|, \epsilon_{\text{floor}})\right)
$$

where $\epsilon_{\text{floor}} = 10^{-10}$ ($-200.0\text{ dBFS}$) prevents $-\infty$ or `NaN` propagation, and subnormal state variables ($|s| < 10^{-30}$) are flushed to $0.0$.

### 0.2 Highpass-First Cytomic Trapezoidal State-Variable Filter (`CytomicSvf64`)

To guarantee unconditional numerical stability during real-time parameter modulation and eliminate low-frequency single-precision damping loss (following Andrew Simper's trapezoidal SVF with Oleg Nesterov's highpass-first state update from `docs/ref/faust/filters.lib`), all biquadratic filtering uses internal `f64` state registers $(s_1, s_2)$:

Given sample rate $f_s$, cutoff frequency $f_c \in (0, 0.499 f_s]$, quality factor $Q > 0$, and gain $G_{\text{dB}}$:

$$
A = 10^{G_{\text{dB}} / 40.0}, \qquad w_0 = \tan\left(\pi \frac{\min(f_c, 0.499 f_s)}{f_s}\right)
$$

The prewarped integrator coefficient $g$, damping factor $k$, and output mixing weights $(m_0, m_1, m_2)$ are defined per filter mode:

| Mode | $g$ | $k$ | $m_0$ (Input $v_0$) | $m_1$ (Bandpass $v_1$) | $m_2$ (Lowpass $v_2$) |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Low-Pass (`LP`)** | $w_0$ | $1 / Q$ | $0$ | $0$ | $1$ |
| **Band-Pass (`BP`)** | $w_0$ | $1 / Q$ | $0$ | $1$ | $0$ |
| **High-Pass (`HP`)** | $w_0$ | $1 / Q$ | $1$ | $-k$ | $-1$ |
| **All-Pass (`AP`)** | $w_0$ | $1 / Q$ | $1$ | $-2k$ | $0$ |
| **Peaking / Bell (`Bell`)** | $w_0$ | $1 / (Q \cdot A)$ | $1$ | $k(A^2 - 1)$ | $0$ |
| **Low-Shelf (`LS`)** | $w_0 / \sqrt{A}$ | $1 / Q$ | $1$ | $k(A - 1)$ | $A^2 - 1$ |
| **High-Shelf (`HS`)** | $w_0 \sqrt{A}$ | $1 / Q$ | $A^2$ | $k A (1 - A)$ | $1 - A^2$ |

With precomputed reciprocal $d = \frac{1.0}{1.0 + g(g + k)}$, each input sample $v_0 = x[n]$ updates $(s_1, s_2)$ via:

$$
\begin{aligned}
h_p &= \left(v_0 - (g + k) s_1 - s_2\right) \cdot d \\
v_1 &= g \cdot h_p + s_1 \\
v_2 &= g \cdot v_1 + s_2 \\
s_1 &\leftarrow v_1 + g \cdot h_p \\
s_2 &\leftarrow v_2 + g \cdot v_1 \\
y[n] &= m_0 v_0 + m_1 v_1 + m_2 v_2
\end{aligned}
$$

> **Note:** For the **High-Pass (`HP`)** mode, $m_0 v_0 + m_1 v_1 + m_2 v_2 = v_0 - k v_1 - v_2 \equiv h_p$ identically; implementations SHOULD return $y_{\text{HP}}[n] = h_p$ directly to save 2 multiplications and avoid low-frequency floating-point cancellation.

### 0.3 First-Order DC Blocker (`DcBlocker1`)

Derived via low-frequency-matched bilinear transform of $H(s) = \frac{s}{s + 2\pi f_b}$ at break frequency $f_b = 10.0\text{ Hz}$:

$$
w_n = \frac{\pi f_b}{f_s}, \qquad b_0 = \frac{1.0}{1.0 + w_n}, \qquad p = \frac{1.0 - w_n}{1.0 + w_n}
$$

$$
y[n] = b_0 \left(x[n] - x[n-1]\right) + p \cdot y[n-1]
$$

### 0.4 2x Polyphase IIR Half-Band Oversampler (`Oversampler2x`)

Applied exclusively around non-linear waveshapers when $f_s < 88200\text{ Hz}$. A half-band polyphase all-pass filter $H(z) = \frac{1}{2}\left[A_0(z^2) + z^{-1} A_1(z^2)\right]$ with $N_c$ total 1st-order all-pass stages ($N_c / 2$ per branch) has transfer-function order $2 N_c + 1$:

* **Per-Channel Real-Time Profile ($N_c = 4$, 9th-Order Elliptic Half-Band, $\text{TBW} = 0.10$, $-70.04\text{ dB}$ Stopband Rejection, $< 4\times 10^{-7}\text{ dB}$ Passband Ripple):**

$$
\begin{aligned}
a_{0,0} &= 0.07986642623635751, \qquad a_{0,1} = 0.54532365118258510 \\
a_{1,0} &= 0.28382934487410993, \qquad a_{1,1} = 0.83441189148073790
\end{aligned}
$$

* **Master Bus & Offline Render Profile ($N_c = 6$, 13th-Order Elliptic Half-Band, $\text{TBW} = 0.07$, $-90.16\text{ dB}$ Stopband Rejection, $0.0000000\text{ dB}$ Passband Ripple up to $20.64\text{ kHz}$ @ $48\text{ kHz}$):**

$$
\begin{aligned}
a_{0,0} &= 0.04935699474709403, \qquad a_{0,1} = 0.35832699224334186, \qquad a_{0,2} = 0.72732865681797480 \\
a_{1,0} &= 0.18115640862181812, \qquad a_{1,1} = 0.54610757297793090, \qquad a_{1,2} = 0.90552323458934270
\end{aligned}
$$

Each 1st-order all-pass stage with coefficient $a$ and states $(x _ {\text{prev}}, y _ {\text{prev}})$ computes:

$$
\mathrm{AP}_a(x) : \quad y = a \cdot (x - y _ {\text{prev}}) + x _ {\text{prev}}, \qquad x _ {\text{prev}} \leftarrow x, \quad y _ {\text{prev}} \leftarrow y
$$

Let $A_0(\cdot) = \mathrm{AP} _ {a_{0, K-1}} \circ \cdots \circ \mathrm{AP} _ {a_{0,0}}$ and $A_1(\cdot) = \mathrm{AP} _ {a_{1, K-1}} \circ \cdots \circ \mathrm{AP} _ {a_{1,0}}$ denote the branch cascades ($K = N_c / 2 \in \lbrace 2, 3 \rbrace$):

* **2x Upsampling ($x[n] \to \lbrace u_0, u_1 \rbrace$ at $2 f_s$, corresponding to time indices $2n$ and $2n+1$):**

$$
u_0 = A^{\text{up}}_0(x[n]), \qquad u_1 = A^{\text{up}}_1(x[n])
$$

* **Non-Linear Waveshaping at $2 f_s$:**

$$
w_0 = f_{\text{NL}}(u_0), \qquad w_1 = f_{\text{NL}}(u_1)
$$

* **2x Downsampling ($\lbrace w_0, w_1 \rbrace \to y[n]$ at $f_s$, evaluated via odd-phase polyphase commutation at $2n+1$):**

$$
\begin{aligned}
d_0 &= A^{\text{down}}_0(w_1), \qquad d_1 = A^{\text{down}}_1(w_0) \\
y[n] &= \frac{1}{2}\left(d_0 + d_1\right)
\end{aligned}
$$

> **Note:** Commuting $w_1 = w[2n+1]$ into $A_0$ and $w_0 = w[2n]$ into $A_1$ implements the $z^{-1}$ high-rate delay in $H(z) = \frac{1}{2}[A_0(z^2) + z^{-1} A_1(z^2)]$ directly without an extra state register and reduces round-trip latency by $0.5\text{ sample}$.

### 0.5 One-Pole Ballistic Coefficients & Quadratic Soft-Knee Gain Computer

To avoid floating-point cancellation at high sample rates or long release times, all time constants $\tau$ (in seconds, where $\tau = \tau_{\text{ms}} \cdot 10^{-3}$) map to one-pole step coefficients via $-\mathrm{expm1}$:

$$
\alpha(\tau) = -\mathrm{expm1}\left(-\frac{1.0}{\max(\tau, 10^{-5}) \cdot f_s}\right) = 1.0 - e^{-\frac{1.0}{\tau f_s}}
$$

A decoupled switching envelope follower $e[n]$ on an input level signal $u[n]$ updates via:

$$
e[n] = e[n-1] + \alpha_{\text{step}} \cdot \left(u[n] - e[n-1]\right), \qquad \alpha_{\text{step}} = \begin{cases}
\alpha(\tau_{\text{att}}) & u[n] > e[n-1] \\
\alpha(\tau_{\text{rel}}) & u[n] \le e[n-1]
\end{cases}
$$

Given input level $x_{\text{dB}}$ (in dBFS), threshold $T$ (dBFS), compression ratio $R \ge 1.0$ (strength $S = 1.0 - \frac{1.0}{R}$), and soft-knee width $W > 0$ (dB), the **Quadratic Soft-Knee Gain Computer** outputs target gain reduction $\Delta G_{\text{dB}}(x_{\text{dB}}) \le 0$:

$$
\Delta G_{\text{dB}}(x_{\text{dB}}; T, R, W) = \begin{cases}
0.0 & x_{\text{dB}} - T \le -\frac{W}{2} \\
-\left(1.0 - \frac{1.0}{R}\right) \frac{\left(x_{\text{dB}} - T + \frac{W}{2}\right)^2}{2.0 W} & -\frac{W}{2} < x_{\text{dB}} - T < +\frac{W}{2} \\
-\left(1.0 - \frac{1.0}{R}\right) \left(x_{\text{dB}} - T\right) & x_{\text{dB}} - T \ge +\frac{W}{2}
\end{cases}
$$

---

## 1. PASS 1: OFFLINE ANALYSIS & PRE-CONDITIONING

### 1.1 Session Scan Metrics & Top-3 Energy Peak Detection

For each stem $i \in \lbrace 1,\ldots,M \rbrace$ with $C_i \in \lbrace 1, 2 \rbrace$ channels and $N$ frames:

**1. Frame Energy & Sample Peak:**

$$
p_i[n] = \frac{1}{C_i} \sum_{c=1}^{C_i} x_{i,c}^2[n], \qquad P_{\text{peak},i} = \max_{n, c} |x_{i,c}[n]|, \qquad P_{\text{peak,dBFS},i} = 20 \log_{10}\left(\max(P_{\text{peak},i}, \epsilon_{\text{floor}})\right)
$$

**2. Gated RMS ($\text{RMS} _ {\text{gated,dBFS},i}$):**

* Divide the stem into non-overlapping $50\text{ ms}$ blocks ($N_b = \lfloor 0.050 f_s \rfloor$).
* Compute block mean square $E_{i,k} = \frac{1}{N_b} \sum_{n \in \text{block } k} p_i[n]$.
* Retain active blocks above the silence threshold ($10 \log_{10}(E_{i,k}) > -70.0\text{ dBFS}$). If no block exceeds $-70.0\text{ dBFS}$, the stem is flagged `is_silent = true` and $\text{RMS} _ {\text{gated,dBFS},i} = -\infty$.
* Otherwise:

$$
\text{RMS} _ {\text{gated,dBFS},i} = 10.0 \log_{10}\left(\frac{1}{|K_{\text{active}}|} \sum_{k \in K_{\text{active}}} E_{i,k}\right)
$$

**3. Crest Factor ($\text{CF} _ {\text{dB},i}$):**

$$
\text{CF} _ {\text{dB},i} = \max\left(0.0, P_{\text{peak,dBFS},i} - \text{RMS} _ {\text{gated,dBFS},i}\right)
$$

**4. Top-3 Highest-Energy Timestamps (`[t_1, t_2, t_3]`):**

* On the raw stereo sum, compute the ITU-R BS.1770-4 K-weighted short-term energy envelope $E_{\text{ST}}[m]$ over a $400\text{ ms}$ sliding window with $100\text{ ms}$ hop size.
* Greedily select up to 3 local maxima $\lbrace m_1, m_2, m_3 \rbrace$ in descending order of $E_{\text{ST}}[m]$ subject to a minimum temporal separation constraint:

$$
|t(m_a) - t(m_b)| \ge \min\left(15.0\text{ s}, 0.15 \cdot D_{\text{sec}}\right) \quad \forall a \neq b
$$

### 1.2 Auto-Gain Staging (`TRIM`)

By default (`auto_trim_mode = "linked"`), RoughCut applies a single shared Pass 1 offset anchored to the loudest non-silent stem's gated RMS so relative live-jam/rehearsal mix balance is preserved while per-stem stages operate at nominal level $L_{\text{nom}} = -18.0\text{ dBFS}$ RMS (overridable by setup profile, sidecar, or CLI/GUI). Opt-in `independent` mode normalizes each non-silent stem separately to $L_{\text{nom}}$, and `off` sets $G_{\text{auto,dB},i} = 0.0$.

$$
G_{\text{auto,dB},i} = \begin{cases}
0.0 & \text{if stem } i \text{ is silent or mode is } \texttt{off} \\
\mathrm{clamp}\left(L_{\text{nom}} - \max_{j \text{ active}} \text{RMS} _ {\text{gated,dBFS},j}, -24.0, +24.0\right) & \text{if mode is } \texttt{linked} \text{ (default)} \\
\mathrm{clamp}\left(L_{\text{nom}} - \text{RMS} _ {\text{gated,dBFS},i}, -24.0, +24.0\right) & \text{if mode is } \texttt{independent}
\end{cases}
$$

$$
g_{\text{trim},i} = 10^{\left(G_{\text{auto,dB},i} + U_{\text{trim,dB},i}\right) / 20.0}, \qquad x^{(\text{trim})} _ {i,c}[n] = g_{\text{trim},i} \cdot x_{i,c}[n]
$$

### 1.3 Master Subsonic Filter, Rumble Cut (`HPF`) & Polarity Invert (`Ø`)

Applied per stem channel immediately after `TRIM` (and prior to `TAME` and non-linear stages) to remove DC offset, subsonic rumble, and optional low-end bleed:

* **Topology:** 2nd-order Butterworth High-Pass (`CytomicSvf64::HP`)
* **Parameters:**

$$
f_c = \begin{cases} \max(\mathrm{clamp}(\text{subsonic\_hpf\_hz}, 10.0, 120.0), 100.0)\text{ Hz} & \text{if Rumble Cut enabled} \\ \mathrm{clamp}(\text{subsonic\_hpf\_hz}, 10.0, 120.0)\text{ Hz} & \text{otherwise (default } 35.0\text{ Hz)} \end{cases}, \qquad Q = \frac{1}{\sqrt{2}} \approx 0.7071067811865475
$$

* **Offline Output:** $x^{(\text{hpf})} _ {i,c}[n] = p_i \cdot \mathrm{SVF} _ {\text{HP}, f_c}\left(x^{(\text{trim})} _ {i,c}[n]\right)$, where $p_i = -1$ if **Polarity Invert (`Ø`)** is active (applied identically to both L and R on stereo stems), else $+1$.
* **Live Preview Transition:** Two parallel always-running SVFs (subsonic and `100 Hz` Rumble Cut) crossfade via a `10 ms` one-pole `hpf_mix_smoother` ($m_{\text{hpf}} \in [0, 1]$), and polarity transitions via a `10 ms` one-pole `polarity_smoother` ($p_i \in [-1, +1]$). Both snap immediately on silent restart (`transport_fade == 0.0`).
* **Post-Limiter Monitor-Only Mono Check (`MONO`):** In live preview only (never baked into offline export), immediately after the safety limiter and alongside `MON` gain:

$$
y^{(\text{mon})} _ {L/R}[n] = y^{(\text{lim})} _ {L/R}[n] + m_{\text{mono}}[n] \cdot \left(\frac{y^{(\text{lim})}_L[n] + y^{(\text{lim})}_R[n]}{2} - y^{(\text{lim})} _ {L/R}[n]\right)
$$

where $m_{\text{mono}}[n] \in [0, 1]$ is smoothed with a `15 ms` one-pole filter (`MONITOR_SMOOTH_SEC`) and snapped on silent restart.

### 1.4 Auto-Peak Tamer (`TAME`)

Automatically enabled on stem $i$ when $\text{CF} _ {\text{dB},i} > 16.0\text{ dB}$ **and** post-auto-trim peak $\left(\text{peak}_{\text{dBFS},i} + G_{\text{auto,dB},i}\right) > -9.0\text{ dBFS}$ (the soft-knee entry of `TAME`; overridable via the per-track `TAME` toggle in GUI/Setup Profile):

**1. Instantaneous Stereo-Linked Peak Detector:**

$$
u_i[n] = \max_{c \in \lbrace 1..C_i \rbrace} \left|x^{(\text{hpf})} _ {i,c}[n]\right|, \qquad u_{\text{dB},i}[n] = 20.0 \log_{10}\left(\max(u_i[n], \epsilon_{\text{floor}})\right)
$$

**2. Gain Computer Parameters:**

* Threshold: $T_{\text{tame}} = -6.0\text{ dBFS}$
* Ratio: $R_{\text{tame}} = 2.0 : 1$ (strength $S_{\text{tame}} = 0.5$)
* Soft-Knee Width: $W_{\text{tame}} = 6.0\text{ dB}$ (compression begins smoothly at $-9.0\text{ dBFS}$ and reaches full $2:1$ slope at $-3.0\text{ dBFS}$, leaving the $-18.0\text{ dBFS}$ RMS body completely untouched).
* Target gain reduction: $r_i[n] = \left|\Delta G_{\text{dB}}(u_{\text{dB},i}[n]; -6.0, 2.0, 6.0)\right| \ge 0.0$.

**3. Dual-Envelope Adaptive Release Ballistics:**

* Fast envelope $e_{\text{fast}}[n]$ and slow crest-persistence envelope $e_{\text{slow}}[n]$ track $r_i[n]$ in the dB domain:
  * Attack time constant: $\tau_{\text{att}} = 1.5\text{ ms}$ (for both fast and slow trackers when $r_i[n] > e[n-1]$)
  * Fast release constant: $\tau_{\text{rel,fast}} = 40.0\text{ ms}$
  * Slow release constant: $\tau_{\text{rel,slow}} = 250.0\text{ ms}$
* Adaptive release blend factor $\lambda[n] \in [0, 1]$:

$$
\lambda[n] = \mathrm{clamp}\left(\frac{e_{\text{slow}}[n]}{\max(e_{\text{fast}}[n], 0.01)}, 0.0, 1.0\right)
$$

$$
\tau_{\text{rel,eff}}[n] = 40.0\text{ ms} + \lambda[n] \cdot (250.0\text{ ms} - 40.0\text{ ms})
$$

* Smoothed gain reduction $\text{GR} _ {\text{tame,dB},i}[n] \ge 0$:

$$
\text{GR} _ {\text{tame,dB},i}[n] = \text{GR} _ {\text{tame,dB},i}[n-1] + \alpha_{\text{tame}}[n] \cdot \left(r_i[n] - \text{GR} _ {\text{tame,dB},i}[n-1]\right)
$$

where $\alpha_{\text{tame}}[n] = \alpha(1.5\text{ ms})$ if $r_i[n] > \text{GR} _ {\text{tame,dB},i}[n-1]$ else $\alpha(\tau_{\text{rel,eff}}[n])$.

* Output:

$$
x^{(\text{tame})} _ {i,c}[n] = 10^{-\text{GR} _ {\text{tame,dB},i}[n] / 20.0} \cdot x^{(\text{hpf})} _ {i,c}[n]
$$

### 1.5 Pan / Balance Law & Stereo Bus Summing

Given per-track pan parameter $p_i \in [-1.0, +1.0]$ (default $0.0$, where $-1.0$ is hard Left and $+1.0$ is hard Right):

* **Mono Stem (`StemChannels::Mono`):** Constant-Power Sine/Cosine Pan Law ($-3.01\text{ dB}$ at center):

$$
\theta_i = \frac{\pi}{4} (p_i + 1.0), \qquad g_{L,i} = \cos(\theta_i), \qquad g_{R,i} = \sin(\theta_i)
$$

$$
s_{i,L}[n] = g_{L,i} x^{(\text{tame})} _ {i,1}[n], \qquad s_{i,R}[n] = g_{R,i} x^{(\text{tame})} _ {i,1}[n]
$$

* **Stereo Stem (`StemChannels::Stereo`):** Unity-Center Stereo Balance Law ($0.0\text{ dB}$ at center so stereo stems retain exact L/R image):

$$
g_{L,i} = \min(1.0, 1.0 - p_i), \qquad g_{R,i} = \min(1.0, 1.0 + p_i)
$$

$$
s_{i,L}[n] = g_{L,i} x^{(\text{tame})} _ {i,L}[n], \qquad s_{i,R}[n] = g_{R,i} x^{(\text{tame})} _ {i,R}[n]
$$

---

## 2. AUTO-CALIBRATE FORMULA (`calc_auto_calibrate_gain`)

When $M_{\text{active}}$ pre-conditioned stems are summed, the resulting stereo bus integrated loudness $L_{\text{sum}}$ (in LUFS) and crest factor $\text{CF} _ {\text{sum}}$ (in dB) vary by up to $15\text{ dB}$ depending on track count, stereo correlation, and transient density.

To guarantee that every Flavor operates in its analog sweet spot—producing **2.0–4.0 dB of natural Gain Reduction** at the default macro setting `GLUE = 0.5`—`roughcut-core::dsp::calibrate` computes a deterministic linear scaling factor prior to the Master Flavor bus stage. Both Live Preview and Offline Export measure $L_{\text{sum}}$ and $\text{CF}_{\text{sum}}$ on the pre-conditioned, panned stereo sum **before** per-stem Flavor stages (see `docs/adr/0001-input-gain-staging-and-calibration.md`). Live Preview freezes calibration while `Solo` is active (`ignore_solo = true`) for safe auditioning; Offline Export recalibrates on soloed stems (`ignore_solo = false`).

### Closed-Form Equation

$$
\boxed{\begin{aligned}
G_{\text{cal,dB}}\left(L_{\text{sum}}, \text{CF} _ {\text{sum}}, \text{flavor}\right) &= \mathrm{clamp}\Bigl(L_{\text{ref}}(\text{flavor}) - L_{\text{sum}} \\
&\quad - k_{\text{cf}}(\text{flavor}) \cdot \mathrm{clamp}\left(\text{CF} _ {\text{sum}} - 12.0, -4.0, +8.0\right), -24.0, +15.0\Bigr)
\end{aligned}}
$$

Linear scaling factor returned by `calc_auto_calibrate_gain`:

$$
\boxed{G_{\text{cal}}\left(L_{\text{sum}}, \text{CF} _ {\text{sum}}, \text{flavor}\right) = 10^{G_{\text{cal,dB}}\left(L_{\text{sum}}, \text{CF} _ {\text{sum}}, \text{flavor}\right) / 20.0}}
$$

### Flavor Calibration Constants

| Flavor ID | UI Label | $L_{\text{ref}}(\text{flavor})$ (LUFS) | $k_{\text{cf}}(\text{flavor})$ (dB/dB) | Physical Justification |
| :--- | :--- | :--- | :--- | :--- |
| `swiss-71` | `SWISS 71` | $-16.5\text{ LUFS}$ | $0.25$ | Magnetic tape saturation + feedback compression responds to quasi-RMS/peak energy. |
| `tube-60` | `TUBE 60` | $-17.0\text{ LUFS}$ | $0.20$ | Slow variable-mu feedback detector ($22\text{ ms}$ attack) ignores ultra-fast transients; lower $k_{\text{cf}}$. |
| `brit-70` | `BRIT 70` | $-16.0\text{ LUFS}$ | $0.30$ | Diode-bridge $12\text{ dB}$ soft-knee engages early across mid-crest program material. |
| `us-2520` | `US 2520` | $-16.5\text{ LUFS}$ | $0.35$ | Fast peak-sensing feedforward detector with `Thrust` HF tilt is sensitive to high-crest transients. |
| `vca-bus` | `VCA BUS` | $-16.0\text{ LUFS}$ | $0.30$ | Quad-VCA feedforward detector with $20\text{ ms}$ attack balances RMS body and peak punch. |

* **Why the Crest Factor term $-k_{\text{cf}} \cdot (\text{CF} _ {\text{sum}} - 12.0)$ is essential:**
  * A dense synth/drum-machine jam has $\text{CF} _ {\text{sum}} \approx 8\text{ dB}$ (peaks sit at $-8\text{ dBFS}$ when loudness is $-16\text{ LUFS}$). Without crest compensation, its low peaks would under-trigger a peak-sensing bus compressor; the negative $(\text{CF} _ {\text{sum}} - 12.0) = -4.0\text{ dB}$ term adds $+1.0\text{ to }+1.4\text{ dB}$ of drive so the compressor still achieves $\approx 2.8\text{ dB}$ GR.
  * Conversely, an uncompressed acoustic/percussion jam has $\text{CF} _ {\text{sum}} \approx 18\text{ dB}$ (peaks reach $+2\text{ dBFS}$ at $-16\text{ LUFS}$). The $+6.0\text{ dB}$ crest offset attenuates the input by $-1.2\text{ to }-2.1\text{ dB}$ so transients yield $\approx 3.5\text{ dB}$ musical GR instead of slamming the compressor to $8+\text{ dB}$ GR.

---

## 3. CLOSED-FORM MODELS FOR THE 5 MASTERING FLAVORS (TRADEMARK-CLEAN)

Let $d = \text{DRIVE} \in [0.0, 1.0]$ (default $0.5$) and $g_{\text{glue}} = \text{GLUE} \in [0.0, 1.0]$ (default $0.5$).

---

### 3.1 `swiss-71` (`SWISS 71` — 1970s Portable 15-ips Field Tape)

* **Architecture:** **2-track stereo bus only** (no per-channel processing prior to stereo summing; channels are summed cleanly as $x_L[n] = G_{\text{cal}} \sum_i s_{i,L}[n]$, $x_R[n] = G_{\text{cal}} \sum_i s_{i,R}[n]$).

#### Stage 1: High-Frequency Magnetic Slew Limiter (1x Rate)

Extracts high frequencies above $f_{\text{split}} = 5500.0\text{ Hz}$ via a 1st-order one-pole lowpass $l[n] = l[n-1] + \alpha(1/(2\pi \cdot 5500)) (x[n] - l[n-1])$, $h[n] = x[n] - l[n]$ and applies level-dependent magnetic self-erasure / slew softening (clean-room derivation from `ToTape6`):

$$
g_{\text{slew}}(d) = 0.65 + 0.85 \cdot d, \qquad \phi[n] = \min\left(|h[n]| \cdot g_{\text{slew}}(d) \cdot \frac{\pi}{2}, \frac{\pi}{2}\right)
$$

$$
x_{\text{slew}}[n] = x[n] - \mathrm{sgn}(h[n]) \cdot \left(1.0 - \cos(\phi[n])\right) \cdot 0.35
$$

#### Stage 2: 2x-Oversampled Asymmetric Tape Hysteresis & Mojo Saturation

Drive gain and automatic level compensation:

$$
G_{\text{drive,dB}}(d) = -3.0 + 9.0 \cdot d \quad (\text{at } d=0.5, G_{\text{drive}} = +1.5\text{ dB}), \qquad g_d = 10^{G_{\text{drive,dB}}(d)/20.0}
$$

Inside `Oversampler2x` (operating at $f_{s,2} = 2 f_s$, step $T_2 = 1/f_{s,2}$):

**1. Asymmetric Tape Bias & RK2 Jiles-Atherton / Langevin State Evolution (clean-room derivation from `HysteresisProcessing` & `HysteresisOps`):**

* Magnetic field input with subtle 2nd-harmonic bias asymmetry ($\beta_{\text{bias}} = 0.035$); the $C^\infty$-smooth $\tanh(4.0(u[k] + 0.25))$ transition eliminates the step discontinuity and differentiator impulse at $u[k] = -0.25$ while preserving exact unity small-signal slope $\left.\frac{dH}{du}\right| _ {u=0} = g_d$:

$$
H[k] = g_d \cdot u[k] + \beta_{\text{bias}} \cdot \left(g_d u[k]\right)^2 \cdot \tanh\left(4.0 \cdot (u[k] + 0.25)\right)
$$

* Alpha-transform time derivative ($\alpha_d = 0.75$):

$$
H_d[k] = \frac{1.0 + \alpha_d}{T_2} \left(H[k] - H[k-1]\right) - \alpha_d H_d[k-1]
$$

* Jiles-Atherton physical constants calibrated for 15-ips field tape (non-V1 operating point at bias width $0.5$, saturation $0.5$):

$$
M_s = 1.25, \qquad a = \frac{M_s}{2.0 + 3.0 \cdot d}, \qquad \alpha_{\text{JA}} = 1.6 \times 10^{-3}, \qquad k_{\text{pin}} = 0.47875, \qquad c = \frac{1}{\sqrt{2}} - 0.01 \approx 0.69710678
$$

* Langevin function $\mathcal{L}(Q)$ and derivative $\mathcal{L}'(Q)$ with 1st-order Taylor guard for $|Q| < 10^{-3}$:

$$
\begin{aligned}
\mathcal{L}(Q) &= \begin{cases}
Q / 3.0 & |Q| < 10^{-3} \\
\coth(Q) - 1/Q & |Q| \ge 10^{-3}
\end{cases} \\
\mathcal{L}'(Q) &= \begin{cases}
1/3.0 & |Q| < 10^{-3} \\
1/Q^2 - \coth^2(Q) + 1.0 & |Q| \ge 10^{-3}
\end{cases}
\end{aligned}
$$

* Explicit Jiles-Atherton Differential Equation $\frac{dM}{dt} = f_{\text{hyst}}(M, H, H_d)$:

$$
\begin{aligned}
Q &= \frac{H + \alpha_{\text{JA}} M}{a}, \qquad M_{\text{diff}} = M_s \mathcal{L}(Q) - M \\
\delta &= \begin{cases}
+1.0 & H_d \ge 0.0 \\
-1.0 & H_d < 0.0
\end{cases} \\
\delta_M &= \begin{cases}
1.0 & \mathrm{sgn}(\delta) = \mathrm{sgn}(M_{\text{diff}}) \\
0.0 & \text{otherwise}
\end{cases} \\
f_1 &= \frac{(1.0 - c) \delta_M M_{\text{diff}}}{(1.0 - c) \delta k_{\text{pin}} - \alpha_{\text{JA}} M_{\text{diff}}}, \qquad f_2 = c \frac{M_s}{a} \mathcal{L}'(Q), \qquad f_3 = 1.0 - c \alpha_{\text{JA}} \frac{M_s}{a} \mathcal{L}'(Q) \\
f_{\text{hyst}}(M, H, H_d) &= H_d \cdot \frac{f_1 + f_2}{f_3}
\end{aligned}
$$

* 2nd-Order Runge-Kutta (`RK2Solver`) Integration & Numerical Stability Guard:

$$
\begin{aligned}
k_1 &= T_2 \cdot f_{\text{hyst}}\left(M[k-1], H[k-1], H_d[k-1]\right) \\
k_2 &= T_2 \cdot f_{\text{hyst}}\left(M[k-1] + 0.5 k_1, 0.5(H[k] + H[k-1]), 0.5(H_d[k] + H_d[k-1])\right) \\
M[k] &= \begin{cases}
M[k-1] + k_2 & \text{if } |M[k-1] + k_2| \le 20.0 \text{ and finite} \\
0.0 & \text{otherwise (with } H_d[k] \leftarrow 0.0\text{)}
\end{cases}
\end{aligned}
$$

* Inverse Initial Susceptibility Normalization ($\mu_{\text{norm}} = \frac{3.0 a}{c M_s} - \alpha_{\text{JA}}$, the exact reciprocal of $\left.\frac{f_2}{f_3}\right| _ {Q=0} = \frac{c M_s / (3a)}{1 - c \alpha_{\text{JA}} M_s / (3a)}$, ensuring exact $1.000000$ / $0.00\text{ dB}$ unity small-signal gain) & `DcBlocker1(10.0 Hz)`:

$$
w[k] = \mathrm{DcBlocker1} _ {10\text{ Hz}}\left(\frac{\mu_{\text{norm}} \cdot M[k]}{g_d}\right)
$$

#### Stage 3: 15-ips Reproduce Head Bump (`82 Hz`) & Gap-Loss HF Roll-Off (`15.5 kHz`)

Cascaded `CytomicSvf64` filters at $1\times$ sample rate:

**1. Sub-Head-Bump Dip (Contour cancellation null):** `CytomicSvf64::Bell` at $f_0 = 42.0\text{ Hz}$, $Q = 1.20$, $G_{\text{dB}} = -1.1\text{ dB}$.

**2. 15-ips Head-Bump Resonance:** `CytomicSvf64::Bell` at $f_{\text{bump}} = 82.0\text{ Hz}$, $Q = 1.45$, gain scaled by `DRIVE`:

$$
G_{\text{bump,dB}}(d) = +1.6 + 2.0 \cdot d \quad (+2.6\text{ dB at } d = 0.5)
$$

**3. 15-ips Gap-Loss & Oxide HF Roll-Off:** `CytomicSvf64::LP` (2nd-order low-pass, $-12\text{ dB/oct}$) at $f_{\text{LP}} = 15500.0\text{ Hz}$, $Q = 0.65$ (gentle $-1.4\text{ dB}$ at $10\text{ kHz}$, $-3.5\text{ dB}$ at $15.5\text{ kHz}$).

#### Stage 4: Tape Magnetic Oxide & Transport Limiter Compression (`GLUE`)

Feedback-style stereo-linked (90% link) magnetic compression stage:

* **Parameters:** Nominal Gain-Computer Ratio $R = 2.2 : 1$ ($S = 1 - 1/R \approx 0.545$), Soft-Knee $W = 9.0\text{ dB}$, Attack $\tau_{\text{att}} = 8.0\text{ ms}$, Release $\tau_{\text{rel}} = 120.0\text{ ms}$. Because the feedback detector senses the $z^{-1}$-delayed wet output $y_{\text{wet}}[n-1]$, the effective steady-state feedback compression ratio above the knee is $R_{\text{eff}} = 1 + S = 2 - 1/R \approx 1.55 : 1$.
* **Threshold & Parallel Mix Mapping:** Defined by the universal `GLUE` law in §4.2 with base threshold $T_0(\text{swiss-71}) = -14.5\text{ dBFS}$.

---

### 3.2 `tube-60` (`TUBE 60` — 1960s Vacuum Tube Console & Vari-Mu)

#### Stage 1: Per-Channel Asymmetric Triode Saturation + `10 Hz` DC Blocker

Applied independently to each stem channel $i, c$ **before stereo summing** inside `Oversampler2x`:

* Each channel $i$ has a deterministic component-tolerance bias offset $\delta_i = 0.015 \cdot \sin(i \cdot 2.39996)$ (golden-angle dispersion ±1.5%).
* Operating point bias $b_{0,i} = 0.085 \cdot (1.0 + \delta_i)$, channel drive $g_{\text{ch}}(d) = 0.6 + 0.9 \cdot d$, and exact small-signal slope normalizer $\mathrm{sech}^2(b_{0,i}) = 1.0 - \tanh^2(b_{0,i})$ (so $\left.\frac{df_{\text{triode}}}{du}\right| _ {u=0} = 1.000000$):

$$
f_{\text{triode}}(u; g_{\text{ch}}, b_{0,i}) = \frac{\tanh(g_{\text{ch}} u + b_{0,i}) - \tanh(b_{0,i})}{g_{\text{ch}} \cdot \left(1.0 - \tanh^2(b_{0,i})\right)} + 0.045 \cdot g_{\text{ch}} \cdot u |u| \cdot e^{-u^2}
$$

* Immediately after 2x downsampling, the even-harmonic DC shift is removed by `DcBlocker1(10.0 Hz)`.

#### Stage 2: Stereo Bus Push-Pull Tube Amplifier & Silky HF Roll-Off

After summing and Auto-Calibrate:

**1. Master Tube Stage (`Oversampler2x`):** Push-pull triode/pentode stage with balanced 2nd and 3rd harmonics and unity small-signal slope, $\mathrm{sech}^2(0.05) = 1.0 - \tanh^2(0.05)$:

$$
f_{\text{bus-tube}}(u) = \frac{\tanh(g_{\text{bus}} u + 0.05) - \tanh(0.05)}{g_{\text{bus}} \cdot \left(1.0 - \tanh^2(0.05)\right)}, \qquad g_{\text{bus}}(d) = 0.75 + 1.10 \cdot d
$$

followed by `DcBlocker1(10.0 Hz)`.

**2. Tube Transformer Output Capacitance HF Roll-Off:** 1st-order low-pass at $f_{\text{LP}} = 18500.0\text{ Hz}$ ($-1.1\text{ dB}$ at $16\text{ kHz}$).

#### Stage 3: Feedback *Vari-Mu* Variable-Ratio Bus Compressor (`GLUE`)

Clean-room continuous-time model inspired by `VariMu` and `FBcompressor_N_chan` (`docs/ref/faust/compressors.lib`):

* **Feedback Topology:** The level detector senses the **compressed output** $y[n-1]$ (stereo-linked 95% via $\sqrt{0.5(y_L^2[n-1] + y_R^2[n-1])}$).
* **Progressive Vari-Mu Transfer Curve (Level-Dependent Effective Ratio $1.0:1 \to 6.0:1$):**
  In a feedback compressor where $x_{\text{dB}} = y_{\text{dB}} + \text{GR} _ {\text{dB}}(y_{\text{dB}})$, the effective input-to-output differential ratio is $R_{\text{eff}} = \frac{d x_{\text{dB}}}{d y_{\text{dB}}} = 1.0 + \frac{d \text{GR} _ {\text{dB}}}{d y_{\text{dB}}}$. Using a $C^2$-smooth quadratic-cubic vari-mu gain law above knee entry ($T_{\text{tube}} - 5.0\text{ dB}$):

$$
e_{\text{over}}[n] = \max\left(0.0, y_{\text{dB}}[n-1] - T_{\text{tube}}(g_{\text{glue}}) + 5.0\right)
$$

$$
\Delta G_{\text{target,dB}}[n] = -\left(0.05 \cdot e_{\text{over}}^2[n] + 0.008 \cdot e_{\text{over}}^3[n]\right)
$$

$$
\Rightarrow R_{\text{eff}}(e_{\text{over}}) = 1.0 + 0.10 \cdot e_{\text{over}} + 0.024 \cdot e_{\text{over}}^2
$$

> **Note:** At threshold $y_{\text{dB}} = T_{\text{tube}}$ where $e_{\text{over}} = 5.0\text{ dB}$, $\text{GR} = 2.25\text{ dB}$ and $R_{\text{eff}} = 2.10:1$; at $y_{\text{dB}} - T_{\text{tube}} = +1.0\text{ dB}$, $\text{GR} = 3.53\text{ dB}$ and $R_{\text{eff}} = 2.46:1$; under heavy drive $e_{\text{over}} = 12.0\text{ dB}$, $R_{\text{eff}} = 5.66:1$.

**Program-Dependent Dual-Stage Time Constants:**

* Attack time constant: $\tau_{\text{att}} = 22.0\text{ ms}$ (classic warm vari-mu attack that lets initial drum/plucked transients bloom).
* Dual-stage release: fast recovery $\tau_{\text{rel,1}} = 160.0\text{ ms}$ blended with slow tube-capacitor discharge $\tau_{\text{rel,2}} = 580.0\text{ ms}$:

$$
\tau_{\text{rel,eff}}[n] = 160.0\text{ ms} + (580.0\text{ ms} - 160.0\text{ ms}) \cdot \mathrm{clamp}\left(\frac{\text{GR} _ {\text{slow,dB}}[n]}{6.0}, 0.0, 1.0\right)
$$

* Base threshold at `GLUE = 0.5`: $T_0(\text{tube-60}) = -17.5\text{ dBFS}$.

---

### 3.3 `brit-70` (`BRIT 70` — 1970s UK Transformer & Diode-Bridge)

#### Stage 1: Per-Channel Frequency-Dependent Iron-Nickel Transformer Saturation (`250 Hz` Pre/De-Emphasis)

Real audio transformers saturate predominantly at low frequencies because core magnetic flux $\Phi(f) \propto \frac{V(f)}{2\pi f}$ increases as frequency drops. We model this analytically per channel **before summing**:

**1. Pre-Emphasis Low-Shelf (`1x` rate):** `CytomicSvf64::LS` at $f_{\text{tx}} = 250.0\text{ Hz}$, $Q = 0.7071$, gain $G_{\text{pre}} = +4.5\text{ dB}$. This drives frequencies below $250\text{ Hz}$ $+4.5\text{ dB}$ harder into the core saturator.

**2. 2x-Oversampled Iron-Nickel Core Waveshaper (`Oversampler2x`):**
Combines the sinusoidal magnetic bridge saturation from `BussColors4` with subtle odd/even core asymmetry and exact small-signal unity slope ($\left.\frac{df_{\text{core}}}{du}\right| _ {u=0} = (0.65 + 0.35) = 1.000000$):

$$
u_{\text{drv}} = g_{\text{tx}}(d) \cdot u, \qquad g_{\text{tx}}(d) = 0.65 + 0.95 \cdot d
$$

$$
f_{\text{core}}(u) = \frac{0.65 \sin\left(\mathrm{clamp}(u_{\text{drv}}, -\frac{\pi}{2}, \frac{\pi}{2})\right) + 0.35 \tanh(u_{\text{drv}}) + 0.03 \cdot u_{\text{drv}}^2 e^{-u_{\text{drv}}^2}}{g_{\text{tx}}(d)}
$$

followed by `DcBlocker1(10.0 Hz)`.

**3. Exact Inverse De-Emphasis Low-Shelf (`1x` rate):** `CytomicSvf64::LS` at $f_{\text{tx}} = 250.0\text{ Hz}$, $Q = 0.7071$, gain $G_{\text{de}} = -4.5\text{ dB}$.

* *Mathematical Property:* At low signal levels ($|u| \ll 1$), $H_{\text{pre}}(z) \cdot H_{\text{de}}(z) = 1.0$ (perfectly flat magnitude and phase!). As low-frequency energy increases, rich 2nd and 3rd harmonics generated above $250\text{ Hz}$ pass unaffected while the fundamental below $250\text{ Hz}$ is attenuated by $-4.5\text{ dB}$, tightening the sub-bass and adding authoritative low-mid harmonic weight.

#### Stage 2: Authoritative Low-Mid Bus Contour (`280 Hz`) & Output Transformer Stage

On the summed stereo bus:

* **Low-Mid Console Weight:** `CytomicSvf64::Bell` at $f_0 = 280.0\text{ Hz}$, $Q = 0.85$, gain $G_{\text{dB}}(d) = +0.6 + 1.0 \cdot d\text{ dB}$ ($+1.1\text{ dB}$ at $d = 0.5$).
* **High-End Air Presence:** `CytomicSvf64::HS` at $f_0 = 12000.0\text{ Hz}$, $Q = 0.7071$, gain $+0.8\text{ dB}$.

#### Stage 3: Diode-Bridge Soft-Knee Bus Compressor (`GLUE`)

* **Gain Computer:** 50/50 linear feedforward + $z^{-1}$ feedback hybrid detector ($0.5 |x[n]| + 0.5 |y_{\text{wet}}[n-1]|$) with a wide **$W = 12.0\text{ dB}$ soft knee** and nominal gain-computer ratio $R = 3.0 : 1$ ($S = 2/3$), yielding a progressive effective compression ratio starting at $2.0 : 1$ near threshold and reaching $\approx 2.1 : 1$ at nominal $3\text{ dB}$ GR (rising smoothly toward $3.0 : 1$ under heavy compression as the feedforward term dominates).
* **Ballistics:** Medium-fast punchy attack $\tau_{\text{att}} = 12.0\text{ ms}$; dual-stage auto-release $\tau_{\text{rel,fast}} = 100.0\text{ ms}$, $\tau_{\text{rel,slow}} = 450.0\text{ ms}$; stereo linkage 85% ($e_{\text{link}} = 0.85 \max(e_L, e_R) + 0.15 e_{L/R}$).
* **Post-Compressor Line-Amp Saturation (`Oversampler2x`):** Subtle cosine bridge rectifier $y \leftarrow y - \mathrm{sgn}(y)(1 - \cos(\min(|y| \cdot 0.45, 1.0))) \cdot 0.15$.
* Base threshold at `GLUE = 0.5`: $T_0(\text{brit-70}) = -15.0\text{ dBFS}$.

---

### 3.4 `us-2520` (`US 2520` — 1970s Discrete Op-Amp & Thrust Bus)

#### Stage 1: Per-Channel Fast Symmetric Discrete Op-Amp Saturation & `1.8 kHz` Mid Presence

Applied per channel **before summing**:

**1. 2x-Oversampled Odd-Harmonic Discrete Op-Amp Transfer Function (`Oversampler2x`):**
Clean-room 9th-order odd Chebyshev/Taylor polynomial inspired by `PurestConsole3Channel`, generating punchy 3rd and 5th harmonic console focus with zero even-harmonic mud:

$$
u_{\text{cl}} = \mathrm{clamp}\left(g_{\text{op}}(d) \cdot u, -1.75, +1.75\right), \qquad g_{\text{op}}(d) = 0.70 + 0.90 \cdot d
$$

$$
f_{\text{opamp}}(u) = \frac{1}{g_{\text{op}}(d)} \left( u_{\text{cl}} - \frac{u_{\text{cl}}^3}{8.0} + \frac{u_{\text{cl}}^5}{128.0} - \frac{u_{\text{cl}}^7}{4096.0} + \frac{u_{\text{cl}}^9}{262144.0} \right)
$$

**2. Forward Midrange Punch (`1800 Hz`):** `CytomicSvf64::Bell` at $f_{\text{mid}} = 1800.0\text{ Hz}$, $Q = 1.10$, gain $G_{\text{mid,dB}}(d) = +0.5 + 1.4 \cdot d\text{ dB}$ ($+1.2\text{ dB}$ at $d = 0.5$).

#### Stage 2: Feedforward Bus Compressor with `Thrust` Pink-Tilt Sidechain Filter (`GLUE`)

To preserve sub-bass and kick-drum impact while locking the midrange and high frequencies into a tight pocket, the compressor sidechain applies a **$+3.0\text{ dB/oct}$ spectral pink-noise tilt filter** above a $90\text{ Hz}$ high-pass cut:
1. **Sidechain `Thrust` Filter Cascade**, with $x_{\text{SC}}[n] = 0.5(x_L[n] + x_R[n])$:
   * **Filter 1 (Sub-Bass Sidechain Cut):** `CytomicSvf64::HP` at $f_1 = 90.0\text{ Hz}$, $Q = 0.7071$.
   * **Filter 2 (Low-Mid Tilt Attenuation):** `CytomicSvf64::LS` at $f_2 = 180.0\text{ Hz}$, $Q = 0.55$, gain $G_2 = -4.5\text{ dB}$.
   * **Filter 3 (High-Mid Tilt Boost):** `CytomicSvf64::HS` at $f_3 = 2400.0\text{ Hz}$, $Q = 0.55$, gain $G_3 = +4.5\text{ dB}$.
   * *Resulting Sidechain Response:* Approximately $+3.0\text{ dB/octave}$ slope from $90\text{ Hz}$ to $8\text{ kHz}$ ($-9\text{ dB}$ at $90\text{ Hz}$, $0\text{ dB}$ at $700\text{ Hz}$, $+4.5\text{ dB}$ above $4\text{ kHz}$), equalizing pink-noise energy per octave across the detector.
2. **Feedforward Gain Computer & Ballistics:**
   * Linear Pre-Detector (`det_env`): `SwitchingEnvelope` ($\tau_{\text{att,det}} = 0.1\text{ ms}$, $\tau_{\text{rel,det}} = 12.0\text{ ms}$) applied to $|x_{\text{SC,tilt}}[n]|$ before `lin_to_db` and the soft-knee gain computer.
   * Ratio: $R = 3.5 : 1$ ($S = 0.7143$)
   * Tight Knee: $W = 4.0\text{ dB}$
   * Attack: $\tau_{\text{att}} = 15.0\text{ ms}$
   * Fast Punchy Release: $\tau_{\text{rel}} = 85.0\text{ ms}$
   * Stereo Link: 100%
   * Base threshold at `GLUE = 0.5`: $T_0(\text{us-2520}) = -15.5\text{ dBFS}$.
3. **Output Transformer Stage (`Oversampler2x`):** Symmetric odd-harmonic transformer soft-clipper $y \leftarrow \tanh(g_{\text{out}} y) / g_{\text{out}}$ with $g_{\text{out}}(d) = 0.5 + 0.7 \cdot d$, preserving exact $1.000000$ small-signal origin slope.

---

### 3.5 `vca-bus` (`VCA BUS` — Modern Analog VCA & Stereo Image)

#### Stage 1: Clean Console Tolerance Summing

Each stem channel $i, c$ undergoes deterministic micro-tolerance gain and high-frequency dispersion modeling precision analog summing resistors/capacitors with ultra-low distortion:

* Gain micro-tolerance: $g_{\text{tol},i,c} = 10^{\delta_{g,i,c} / 20.0}$ where $\delta_{g,i,c} = 0.035 \cdot \cos(3.17 \cdot i + 1.57 \cdot c)\text{ dB}$ ($\pm 0.035\text{ dB}$).
* Ultra-linear summing into the stereo bus (< 0.002% THD prior to the VCA drive stage).

#### Stage 2: Feedforward Quad-VCA Bus Compressor with Parallel RC Auto-Release (`GLUE`)

**1. Pre-Detector, Ratio & Attack Scaling with `GLUE`:**

* Stereo-RMS Pre-Detector (`det_env`): Raw stereo RMS level $u_{\text{raw}}[n] = \sqrt{0.5(x_L^2[n] + x_R^2[n])}$ is smoothed by a linear `SwitchingEnvelope` ($\tau_{\text{att,det}} = 0.1\text{ ms}$, $\tau_{\text{rel,det}} = 12.0\text{ ms}$) before `lin_to_db` and the soft-knee gain computer producing $r[n]$.
* Ratio: $R(g_{\text{glue}}) = 2.0 + 2.0 \cdot \max(0.0, 2.0 g_{\text{glue}} - 1.0)$ ($2.0:1$ for $g_{\text{glue}} \le 0.5$, smoothly increasing to $4.0:1$ at $g_{\text{glue}} = 1.0$).
* Knee Width: $W = 3.0\text{ dB}$
* Slow Transient-Pass Attack: $\tau_{\text{att}}(g_{\text{glue}}) = 25.0\text{ ms} - 10.0\text{ ms} \cdot g_{\text{glue}}$ ($20.0\text{ ms}$ at nominal $g_{\text{glue}} = 0.5$).

**2. Dual-Capacitor Parallel RC Auto-Release Circuit:**
Models the hardware dual-RC auto-release network where a fast capacitor $C_1$ ($\tau_{r1} = 75.0\text{ ms}$) handles brief transient peaks while a slow parallel storage capacitor $C_2$ ($\tau_{\text{charge,2}} = 180.0\text{ ms}$, $\tau_{r2} = 800.0\text{ ms}$) charges during sustained gain reduction:

$$
\begin{aligned}
v_1[n] &= v_1[n-1] + \alpha_{\text{step},1} \cdot \left(r[n] - v_1[n-1]\right), \qquad \alpha_{\text{step},1} = \begin{cases}
\alpha(\tau_{\text{att}}) & r[n] > v_1[n-1] \\
\alpha(75.0\text{ ms}) & r[n] \le v_1[n-1]
\end{cases} \\
v_2[n] &= v_2[n-1] + \alpha_{\text{step},2} \cdot \left(r[n] - v_2[n-1]\right), \qquad \alpha_{\text{step},2} = \begin{cases}
\alpha(180.0\text{ ms}) & r[n] > v_2[n-1] \\
\alpha(800.0\text{ ms}) & r[n] \le v_2[n-1]
\end{cases} \\
\text{GR} _ {\text{vca,dB}}[n] &= \max\left(v_1[n], v_2[n]\right)
\end{aligned}
$$

* Base threshold at `GLUE = 0.5`: $T_0(\text{vca-bus}) = -14.5\text{ dBFS}$.

#### Stage 3: VCA Harmonic Drive (`Oversampler2x`) & Musical Console Shelving EQ (`50 Hz` / `16 kHz`)

**1. VCA Harmonic Drive (`Oversampler2x`):**

$$
f_{\text{vca}}(u; d) = \frac{\mathrm{asinh}(g_{\text{vca}}(d) \cdot u)}{g_{\text{vca}}(d)}, \qquad g_{\text{vca}}(d) = 0.40 + 1.40 \cdot d
$$

Notice that $\mathrm{asinh}(g u)/g$ has exact small-signal unity slope ($\left.\frac{df_{\text{vca}}}{du}\right| _ {u=0} = 1.000000$) and is smoother and cleaner than $\tanh$ around the origin, preserving modern low-end definition while gently rounding peaks.

**2. Musical Console Shelving EQ (`1x` rate, scaled by `DRIVE`):**

* **Sub-Punch Low Shelf:** `CytomicSvf64::LS` at $f_{\text{LS}} = 50.0\text{ Hz}$, $Q = 0.75$, gain $G_{\text{LS,dB}}(d) = +0.5 + 2.0 \cdot d\text{ dB}$ ($+1.5\text{ dB}$ at $d = 0.5$).
* **Top-End Air High Shelf:** `CytomicSvf64::HS` at $f_{\text{HS}} = 16000.0\text{ Hz}$, $Q = 0.7071$, gain $G_{\text{HS,dB}}(d) = +0.5 + 2.0 \cdot d\text{ dB}$ ($+1.5\text{ dB}$ at $d = 0.5$).

---

## 4. MASTER MACRO MAPPING & M/S BASS-MONOING (`130 Hz` LR4)

The four bottom-bar rotary macro controls (`DRIVE`, `GLUE`, `TONE`, `WIDTH`) map deterministically across all 5 Flavors and are smoothed per sample via a $10.0\text{ ms}$ one-pole parameter smoother, $\alpha_{\text{param}} = \alpha(10.0\text{ ms})$, to eliminate zipper noise during real-time GUI rotation.

### 4.1 `DRIVE` ($d \in [0.0, 1.0]$, Default $0.5$)

Each Flavor's saturation stage uses the explicit $g(d)$ formulas in §3, paired with an automatic post-saturation trim compensation $G_{\text{trim-comp,dB}}(d)$ so sweeping `DRIVE` from $0.0 \to 1.0$ changes harmonic density and saturation color without causing jarring volume jumps ($\pm 0.3\text{ dB}$ perceived loudness stability):

$$
G_{\text{trim-comp,dB}}(d) = -\kappa_{\text{comp}}(\text{flavor}) \cdot (d - 0.5)
$$

where $\kappa_{\text{comp}} = 1.8\text{ dB}$ for `swiss-71` and `tube-60`, $1.4\text{ dB}$ for `brit-70` and `us-2520`, and $2.2\text{ dB}$ for `vca-bus` (compensating its $50\text{ Hz}/16\text{ kHz}$ shelves).

### 4.2 `GLUE` ($g_{\text{glue}} \in [0.0, 1.0]$, Default $0.5$)

`GLUE` simultaneously controls **compressor threshold lowering**, **parallel dry/wet compression mix**, and **automatic makeup gain**:

**1. Threshold Shift $\Delta T_{\text{dB}}(g_{\text{glue}})$ relative to Flavor Base Threshold $T_0(\text{flavor})$:**

$$
\Delta T_{\text{dB}}(g_{\text{glue}}) = \begin{cases}
+4.0 \cdot (1.0 - 2.0 g_{\text{glue}}) & 0.0 \le g_{\text{glue}} \le 0.5 \\
-12.0 \cdot (g_{\text{glue}} - 0.5) & 0.5 < g_{\text{glue}} \le 1.0
\end{cases}
$$

$$
T(\text{flavor}, g_{\text{glue}}) = T_0(\text{flavor}) + \Delta T_{\text{dB}}(g_{\text{glue}})
$$

* At $g_{\text{glue}} = 0.5$: $\Delta T_{\text{dB}} = 0.0\text{ dB}$, yielding **2.0–4.0 dB of Gain Reduction**.
* At $g_{\text{glue}} = 1.0$: $\Delta T_{\text{dB}} = -6.0\text{ dB}$, yielding **5.0–7.5 dB of dense bus compression**.

**2. Automatic Makeup Gain $G_{\text{makeup,dB}}(g_{\text{glue}})$:**

$$
G_{\text{makeup,dB}}(g_{\text{glue}}) = \begin{cases}
2.6 \cdot (2.0 g_{\text{glue}}) & 0.0 \le g_{\text{glue}} \le 0.5 \\
2.6 + 3.4 \cdot (2.0 g_{\text{glue}} - 1.0) & 0.5 < g_{\text{glue}} \le 1.0
\end{cases}
$$

**3. Parallel Wet/Dry Mix $M_{\text{wet}}(g_{\text{glue}})$:**

$$
M_{\text{wet}}(g_{\text{glue}}) = \sin\left(\frac{\pi}{2} \min\left(1.0, \frac{g_{\text{glue}}}{0.5}\right)\right)
$$

* At $g_{\text{glue}} = 0.0$: $M_{\text{wet}} = 0.0$ (100% uncompressed dry path).
* For $g_{\text{glue}} \in (0.0, 0.5)$: equal-power/phase-coherent parallel compression blend.
* For $g_{\text{glue}} \ge 0.5$: $M_{\text{wet}} = 1.0$ (100% through compressor, threshold deepens).

$$
y_{\text{comp}}[n] = \left(1.0 - M_{\text{wet}}(g_{\text{glue}})\right) x_{\text{in}}[n] + M_{\text{wet}}(g_{\text{glue}}) \cdot 10^{\left(G_{\text{makeup,dB}}(g_{\text{glue}}) - \text{GR} _ {\text{dB}}[n]\right)/20.0} x_{\text{in}}[n]
$$

### 4.3 `TONE` ($t \in [-1.0, +1.0]$, Default $0.0$) — Symmetric Baxandall Tilt EQ

Implemented as two cascaded complementary `CytomicSvf64` shelving filters centered at the musical pivot frequency $f_{\text{pivot}} = 650.0\text{ Hz}$ with gentle broad slope $Q_{\text{tilt}} = 0.55$:

**1. Low-Shelf Stage (`CytomicSvf64::LS`):**

$$
f_c = 650.0\text{ Hz}, \qquad Q = 0.55, \qquad G_{\text{LS,dB}}(t) = -4.5 \cdot t\text{ dB}
$$

**2. High-Shelf Stage (`CytomicSvf64::HS`):**

$$
f_c = 650.0\text{ Hz}, \qquad Q = 0.55, \qquad G_{\text{HS,dB}}(t) = +4.5 \cdot t\text{ dB}
$$

* **Behavior:**
  * At $t = 0.0$: $G_{\text{LS}} = G_{\text{HS}} = 0.0\text{ dB}$ (bit-exact identity flat response).
  * At $t = -1.0$ (Warm): $+4.5\text{ dB}$ low-mid/bass weight below $650\text{ Hz}$ and $-4.5\text{ dB}$ silky top-end attenuation above $650\text{ Hz}$ ($9.0\text{ dB}$ total tilt).
  * At $t = +1.0$ (Open Air): $-4.5\text{ dB}$ low tightening below $650\text{ Hz}$ and $+4.5\text{ dB}$ open presence/air above $650\text{ Hz}$.

### 4.4 `WIDTH` ($w \in [0.0, 2.0]$, Default $1.0$) & 4th-Order Linkwitz-Riley (`130 Hz`) Bass-Monoing

To widen the stereo field while keeping sub-bass ($< 130\text{ Hz}$) strictly mono and phase-coherent (preventing club/vinyl/phone speaker phase cancellation):

```mermaid
flowchart LR
    L_IN["L[n]"] --> MS_ENC["M/S Encode: M=(L+R)/2, S=(L-R)/2"]
    R_IN["R[n]"] --> MS_ENC
    MS_ENC -- "Mid M[n]" --> AP["Phase-Match All-Pass: SVF_AP(130 Hz, Q=0.7071)"]
    MS_ENC -- "Side S[n]" --> HP1["LR4 Stage 1: SVF_HP(130 Hz, Q=0.7071)"]
    HP1 --> HP2["LR4 Stage 2: SVF_HP(130 Hz, Q=0.7071)"]
    HP2 --> AIR["Side Air Shelf (active when w &gt; 1.0): SVF_HS(8500 Hz, +3*(w-1) dB)"]
    AIR --> SCALE["Multiply Side by w (0.0 .. 2.0)"]
    AP --> MS_DEC["M/S Decode: L_out = M_ap + S', R_out = M_ap - S'"]
    SCALE --> MS_DEC
```

**1. Mid/Side Encoding:**

$$
M[n] = 0.5 \cdot \left(L[n] + R[n]\right), \qquad S[n] = 0.5 \cdot \left(L[n] - R[n]\right)
$$

**2. 4th-Order Linkwitz-Riley (`LR4`) High-Pass Filter on Side Channel ($f_{\text{xover}} = 130.0\text{ Hz}$):**
Constructed by cascading two identical 2nd-order Butterworth High-Pass `CytomicSvf64::HP` sections (following `highpassLR4` in `docs/ref/faust/filters.lib:6529`):

$$
f_{\text{xover}} = 130.0\text{ Hz}, \qquad Q_{\text{BW}} = \frac{1}{\sqrt{2}} \approx 0.7071067811865475
$$

$$
S_{\text{HP},1}[n] = \mathrm{SVF} _ {\text{HP},1}\left(S[n]; 130.0, Q_{\text{BW}}\right), \qquad S_{\text{LR4}}[n] = \mathrm{SVF} _ {\text{HP},2}\left(S_{\text{HP},1}[n]; 130.0, Q_{\text{BW}}\right)
$$

This provides $-6.02\text{ dB}$ attenuation at $130.0\text{ Hz}$ and a steep $-24.0\text{ dB/octave}$ roll-off below $130.0\text{ Hz}$, ensuring frequencies below $100\text{ Hz}$ are strictly mono.

**3. All-Pass Phase Compensation on Mid Channel ($M_{\text{AP}}[n]$):**
Because an `LR4` crossover sum $\mathrm{LP} _ {\text{LR4}}(z) + \mathrm{HP} _ {\text{LR4}}(z)$ equals a 2nd-order Butterworth All-Pass filter $\mathrm{AP} _ {\text{BW}}(z)$, passing $M[n]$ through a single 2nd-order Butterworth All-Pass (`CytomicSvf64::AP` at $f_{\text{xover}} = 130.0\text{ Hz}$, $Q = Q_{\text{BW}}$) aligns the phase of $M_{\text{AP}}[n]$ with $S_{\text{LR4}}[n]$ across the entire audible spectrum:

$$
M_{\text{AP}}[n] = \mathrm{SVF} _ {\text{AP}}\left(M[n]; 130.0, Q_{\text{BW}}\right)
$$

**4. Side Air Shelf Enhancement (for $w > 1.0$) & Width Scaling:**
When $w > 1.0$, a subtle Side-only High-Shelf `CytomicSvf64::HS` at $f_{\text{air}} = 8500.0\text{ Hz}$, $Q = 0.7071$ boosts upper-octave stereo air:

$$
G_{\text{side-air,dB}}(w) = +3.0 \cdot \max(0.0, w - 1.0)\text{ dB}
$$

$$
S'[n] = w \cdot \mathrm{SVF} _ {\text{HS}}\left(S_{\text{LR4}}[n]; 8500.0, 0.7071, G_{\text{side-air,dB}}(w)\right)
$$

**5. Mid/Side Decoding:**

$$
L_{\text{out}}[n] = M_{\text{AP}}[n] + S'[n], \qquad R_{\text{out}}[n] = M_{\text{AP}}[n] - S'[n]
$$

---

## 5. FINAL STAGE: ITU-R BS.1770-4 TRUE-PEAK LOOKAHEAD LIMITER & VU BALLISTICS

### 5.1 4x Polyphase FIR True-Peak Detector & Lookahead Limiter

To enforce the format-aware ceilings (`-1.0 dBTP` lossless vs `-1.5 dBTP` lossy):

**1. 4x Oversampled Inter-Sample Peak Detection (ITU-R BS.1770-4 Annex 2 Table 3):**
Each input sample $x_c[n]$ is convolved across 4 polyphase 12-tap FIR sub-filters $h_{p,k}$ ($p \in \lbrace 0,1,2,3 \rbrace$, $k \in \lbrace 0..11 \rbrace$):

$$
x_{\text{TP},c}[n] = \max_{p \in \lbrace 0..3 \rbrace} \left| \sum_{k=0}^{11} h_{p,k} x_c[n - k] \right|, \qquad e_{\text{TP}}[n] = \max\left(x_{\text{TP},L}[n], x_{\text{TP},R}[n]\right)
$$

where the standardized ITU-R BS.1770-4 Table 3 polyphase coefficient matrix $h_{p,k}$ (exact binary fractions $N_{p,k} \cdot 2^{-13}$) is:

| Tap $k$ | Phase $p = 0$ ($h_{0,k}$) | Phase $p = 1$ ($h_{1,k}$) | Phase $p = 2$ ($h_{2,k}$) | Phase $p = 3$ ($h_{3,k}$) |
| :---: | :---: | :---: | :---: | :---: |
| `0` | `+0.0017089843750` | `-0.0291748046875` | `-0.0189208984375` | `-0.0083007812500` |
| `1` | `+0.0109863281250` | `+0.0292968750000` | `+0.0273437500000` | `+0.0148925781250` |
| `2` | `-0.0196533203125` | `-0.0517578125000` | `-0.0502929687500` | `-0.0266113281250` |
| `3` | `+0.0332031250000` | `+0.0891113281250` | `+0.0915527343750` | `+0.0476074218750` |
| `4` | `-0.0594482421875` | `-0.1665039062500` | `-0.2003173828125` | `-0.1022949218750` |
| `5` | `+0.1373291015625` | `+0.4650878906250` | `+0.7797851562500` | `+0.9721679687500` |
| `6` | `+0.9721679687500` | `+0.7797851562500` | `+0.4650878906250` | `+0.1373291015625` |
| `7` | `-0.1022949218750` | `-0.2003173828125` | `-0.1665039062500` | `-0.0594482421875` |
| `8` | `+0.0476074218750` | `+0.0915527343750` | `+0.0891113281250` | `+0.0332031250000` |
| `9` | `-0.0266113281250` | `-0.0502929687500` | `-0.0517578125000` | `-0.0196533203125` |
| `10` | `+0.0148925781250` | `+0.0273437500000` | `+0.0292968750000` | `+0.0109863281250` |
| `11` | `-0.0083007812500` | `-0.0189208984375` | `-0.0291748046875` | `+0.0017089843750` |

**2. Lookahead Peak-Hold & Attack/Release Smoothing (adapted from `limiter_lad_stereo` in `docs/ref/faust/compressors.lib:1492`):**

* Lookahead delay: $N_{\text{LA}} = \lfloor \tau_{\text{LA}} f_s \rfloor$ where $\tau_{\text{LA}} = 5.0\text{ ms}$ (offline export) or $1.5\text{ ms}$ (real-time preview).
* Hold time: $\tau_{\text{hold}} = \tau_{\text{LA}}$, Release time: $\tau_{\text{rel}} = 65.0\text{ ms}$.
* Target attenuation for linear ceiling $C \in \lbrace 10^{-1.0/20.0}, 10^{-1.5/20.0} \rbrace$:

$$
g_{\text{target}}[n] = \min\left(1.0, \frac{C}{\max(e_{\text{TP}}[n], \epsilon_{\text{floor}})}\right)
$$

* Sliding minimum hold filter over window $N_{\text{LA}}$ followed by 1st-order attack/release smoothing ensures $g_{\text{lim}}[n]$ reaches $g_{\text{target}}$ seamlessly at the exact delayed peak sample $x_c[n - N_{\text{LA}}]$:

$$
y_{\text{final},c}[n] = g_{\text{lim}}[n] \cdot x_c[n - N_{\text{LA}}]
$$

### 5.2 Gain Reduction (GR) VU Meter Ballistics (`300 ms` ANSI C16.5)

For the bottom-bar `roughcut-ui` Gain Reduction VU meter (`docs/SPECS.md` §6), the instantaneous active Flavor gain reduction $\text{GR} _ {\text{flavor,dB}}[n] \ge 0$ is smoothed via a 1st-order ANSI C16.5 $300.0\text{ ms}$ integration filter:

$$
\text{GR} _ {\text{VU,dB}}[n] = \text{GR} _ {\text{VU,dB}}[n-1] + \alpha(300.0\text{ ms}) \cdot \left(\text{GR} _ {\text{flavor,dB}}[n] - \text{GR} _ {\text{VU,dB}}[n-1]\right)
$$

### 5.3 Implementation & Real-Time Safety Constraints

* **Feedback Unit Delay (`tube-60` §3.2):** The feedback sidechain detector MUST read the 1-sample delayed stereo output $y[n-1]$ ($z^{-1}$ unit delay) rather than solving an implicit algebraic loop, and MUST clamp $\text{GR} _ {\text{tube,dB}}[n] \in [0.0, 18.0]\text{ dB}$.
* **$O(1)$ Fixed-Capacity Monotonic Deque (`Limiter` §5.1):** The lookahead sliding-minimum filter over $N_{\text{LA}}$ samples MUST be backed by pre-allocated fixed-size ring arrays of length $N_{\text{LA}} + 1$ (zero dynamic resizing on the real-time `cpal` thread), guaranteeing strictly $O(1)$ amortized updates per frame.


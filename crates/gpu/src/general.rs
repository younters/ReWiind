//! Spec 04d. Pick the pipeline *before* packing vertices. A batch retains
//! that choice even if a specialisation finishes during an allocation wait.
use alchemii_gfx::Backend;

use crate::{
    FastMap, Renderer, geometry,
    pipeline::{Fixed, Pass, Pipeline, Plan},
};

pub(super) struct General {
    /// The general shader, unless the background compiler makes and keeps it.
    pub(super) module: Option<alchemii_gfx::Shader>,
    pub(super) variants: FastMap<Fixed, alchemii_gfx::Pipeline>,
    #[cfg(target_arch = "wasm32")]
    jobs: Option<background::Jobs>,
}

/// Pipeline selection for browser replays and live rendering.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
pub enum PipelineMode {
    Background,
    General,
    Specialized,
}

impl<B: Backend> Renderer<B> {
    /// Force every standard draw through the data-driven pipeline for
    /// reference comparisons. Configure before the first draw.
    pub fn force_general_pipelines(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        for image in self.window_images() {
            if image.replacements.is_none() && image.anisotropy == 1 {
                image.force_general_pipelines();
            }
        }
        self.enable_general(false);
    }

    pub(super) fn enable_general(&mut self, background: bool) {
        assert!(self.batch_states.is_empty());
        assert!(self.replacements.is_none() && self.anisotropy == 1);
        let multisampled = self.depth.sample_count() > 1;
        let module = crate::source::general(&self.gfx, multisampled);
        self.general = Some(General {
            module: Some(module),
            variants: FastMap::default(),
            #[cfg(target_arch = "wasm32")]
            jobs: background.then(background::Jobs::default),
        });
        self.uniform_stride = alchemii_shader::GENERAL_SIZE
            .next_multiple_of(self.gfx.limit(alchemii_gfx::Limit::UniformAlignment) as usize);
        self.stats.shaders += 1;
        if background {
            for variant in Fixed::startup() {
                self.variant(variant);
            }
        }
    }

    fn variant(&mut self, fixed: Fixed) -> alchemii_gfx::Pipeline {
        let general = self.general.as_mut().expect("enabled general path");
        *general.variants.entry(fixed).or_insert_with(|| {
            self.stats.pipelines += 1;
            self.gfx.create_pipeline(
                &fixed.desc(
                    general
                        .module
                        .expect("the background compiler makes variants before they are chosen"),
                    self.depth.sample_count(),
                    None,
                    false,
                ),
            )
        })
    }

    pub(super) fn select_pipeline(&mut self, plan: &mut Plan, draw: &alchemii_render::Draw) {
        // The general shader neither repacks nor applies a logic operation.
        if self.general.is_none() || plan.bitwise_logic {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if let Some(jobs) = self.general.as_mut().and_then(|g| g.jobs.as_mut()) {
            let (ready, added) = jobs.request(plan, &self.pipelines);
            if added && self.descriptions.len() < 512 {
                self.descriptions
                    .push(Plan::description(draw, 0, plan.repack()));
            }
            if ready {
                return;
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.general.as_ref().is_some_and(|g| g.module.is_none())
            && !self.select_in_background(plan, draw)
        {
            return;
        }
        plan.general = true;
        plan.layout = geometry::Layout::FULL;
    }

    pub(super) fn for_pass(
        &mut self,
        pipeline: &Pipeline,
        depth: bool,
        general: bool,
        pass: Pass,
    ) -> alchemii_gfx::Pipeline {
        if general {
            self.variant(pipeline.fixed(pass, depth))
        } else {
            self.compile(pipeline, depth)
        }
    }
}

/// The browser's scheme on native back ends, with the compiler of `ahead.rs`.
#[cfg(not(target_arch = "wasm32"))]
impl<B: Backend> Renderer<B> {
    /// Draws a state with the general pipeline until its own is compiled in the background,
    /// instead of waiting for it. The pictures are the same; the general pipeline takes more
    /// GPU time. When a variant of it is missing too, the state waits for its own as before.
    /// Call once the renderer is configured, before the first draw. Texture replacements and
    /// anisotropic filtering have no general pipeline: a renderer with either keeps waiting.
    pub fn draw_while_compiling(&mut self)
    where
        B: Send,
    {
        assert!(self.batch_states.is_empty());
        for image in self.window_images() {
            image.draw_while_compiling();
        }
        if self.replacements.is_some() || self.anisotropy != 1 || self.general.is_some() {
            return;
        }
        self.general = Some(General {
            module: None,
            variants: FastMap::default(),
        });
        self.uniform_stride = alchemii_shader::GENERAL_SIZE
            .next_multiple_of(self.gfx.limit(alchemii_gfx::Limit::UniformAlignment) as usize);
        let compiler = self.compiler();
        for variant in Fixed::startup() {
            compiler.want_general(variant);
        }
        for variant in Fixed::rarer() {
            compiler.want_general_later(variant);
        }
    }

    /// The general pipeline for a fixed state, if it is there or quick to make.
    fn ready_variant(&mut self, fixed: Fixed) -> Option<alchemii_gfx::Pipeline> {
        let general = self.general.as_mut()?;
        if let Some(&ready) = general.variants.get(&fixed) {
            return Some(ready);
        }
        let ahead = self.ahead.as_ref()?;
        // The driver has the compiled code of a variant that differs only in the depth test.
        if let Some(shader) = ahead.general_shader()
            && general.variants.keys().any(|made| made.same_code(&fixed))
        {
            let samples = self.depth.sample_count();
            let made = self
                .gfx
                .create_pipeline(&fixed.desc(shader, samples, None, false));
            general.variants.insert(fixed, made);
            return Some(made);
        }
        ahead.want_general(fixed);
        None
    }

    /// Whether to draw this state with the general pipeline. If not, `plan` has its own
    /// pipelines or waits for them.
    fn select_in_background(&mut self, plan: &mut Plan, draw: &alchemii_render::Draw) -> bool {
        if self.look_up(plan) {
            return false;
        }
        self.take_finished();
        if self.look_up(plan) {
            return false;
        }
        let Some(ahead) = &self.ahead else {
            return false;
        };
        let mut added = false;
        for (pipeline, compiled) in plan.passes().into_iter().zip(plan.compiled) {
            if let (Some(pipeline), None) = (pipeline, compiled) {
                added |= ahead.want(&(pipeline.clone(), true));
            }
        }
        if added && self.descriptions.len() < crate::DESCRIPTIONS {
            self.descriptions.push(Plan::description(
                draw,
                crate::mipmapped_linear(draw),
                plan.repack(),
            ));
        }
        let mut compiled = [None; 3];
        let mut ready = true;
        for (index, (pipeline, pass)) in plan.passes().into_iter().zip(Pass::ALL).enumerate() {
            if let Some(pipeline) = pipeline {
                compiled[index] = self.ready_variant(pipeline.fixed(pass, true));
                ready &= compiled[index].is_some();
            }
        }
        if ready {
            plan.compiled = compiled;
        } else {
            self.stats.general_misses += 1;
        }
        ready
    }

    /// Notes the plan's own pipelines that are compiled. Returns whether all are.
    fn look_up(&self, plan: &mut Plan) -> bool {
        plan.compiled = plan
            .passes()
            .map(|pipeline| self.pipelines.get(pipeline?).copied());
        plan.passes()
            .iter()
            .zip(plan.compiled)
            .all(|(pipeline, compiled)| pipeline.is_none() || compiled.is_some())
    }

    /// Whether the batch can be drawn without the depth buffer right now. While a pipeline
    /// for that is being compiled, those with the depth buffer draw the same: every test
    /// always passes and nothing writes depth.
    pub(crate) fn depthless_ready(&mut self) -> bool {
        if self.general.as_ref().is_none_or(|g| g.module.is_some()) {
            return true;
        }
        let missing = self.want_depthless();
        if !missing {
            return true;
        }
        self.take_finished();
        !self.want_depthless()
    }

    /// Whether a pipeline for a pass without the depth buffer is missing; asks for it if so.
    fn want_depthless(&mut self) -> bool {
        let mut missing = false;
        let states = std::mem::take(&mut self.batch_states);
        for pipelines in states.iter().map(|state| &state.pipelines) {
            let Some((main, alpha)) = &pipelines.depthless_plan else {
                missing = true;
                continue;
            };
            for (pipeline, pass) in
                std::iter::once((main, Pass::Main)).chain(alpha.as_ref().map(|a| (a, Pass::Alpha)))
            {
                if pipelines.general {
                    missing |= self.ready_variant(pipeline.fixed(pass, false)).is_none();
                } else if !self.depthless_pipelines.contains_key(pipeline) {
                    if let Some(ahead) = &self.ahead {
                        ahead.want(&(pipeline.clone(), false));
                    }
                    missing = true;
                }
            }
        }
        self.batch_states = states;
        missing
    }
}

#[cfg(target_arch = "wasm32")]
mod background {
    use super::*;
    use alchemii_gfx::Status;
    use std::{cell::RefCell, collections::VecDeque, rc::Rc};

    type Cache = FastMap<Pipeline, alchemii_gfx::Pipeline>;
    type ResultQueue = Rc<RefCell<Vec<(Pipeline, bool, Option<alchemii_gfx::Pipeline>)>>>;

    #[derive(Default)]
    pub(super) struct Jobs {
        pending: [FastMap<Pipeline, ()>; 2],
        todo: VecDeque<(Pipeline, bool)>,
        active: usize,
        finished: ResultQueue,
    }

    impl Jobs {
        fn enqueue(&mut self, pipeline: &Pipeline, attached: bool) -> bool {
            let pending = &mut self.pending[attached as usize];
            if pending.len() >= 512 || pending.contains_key(pipeline) {
                return false;
            }
            pending.insert(pipeline.clone(), ());
            self.todo.push_back((pipeline.clone(), attached));
            true
        }

        pub(super) fn request(&mut self, plan: &Plan, depth: &Cache) -> (bool, bool) {
            let mut ready = true;
            let mut added = false;
            for pipeline in std::iter::once(&plan.main)
                .chain(&plan.alpha)
                .chain(&plan.early)
            {
                if !depth.contains_key(pipeline) {
                    ready = false;
                    added |= self.enqueue(pipeline, true);
                }
            }
            (ready, added)
        }
    }

    impl<B: Backend> Renderer<B> {
        /// Only a complete batch can tell us whether we can omit depth.
        /// While its depthless specialisations compile, the normal pipelines
        /// are valid for the whole pass: every test is Always and no draw
        /// or fill writes depth. Never change layouts after packing vertices.
        pub(crate) fn depthless_ready(&mut self) -> bool {
            let Some(jobs) = self.general.as_mut().and_then(|g| g.jobs.as_mut()) else {
                return true;
            };
            let mut ready = true;
            for state in &self.batch_states {
                let pipelines = &state.pipelines;
                let Some((main, alpha)) = &pipelines.depthless_plan else {
                    return false;
                };
                for pipeline in std::iter::once(main).chain(alpha) {
                    if !self.depthless_pipelines.contains_key(pipeline) {
                        jobs.enqueue(pipeline, false);
                        if !pipelines.general {
                            ready = false;
                        }
                    }
                }
            }
            ready
        }

        /// Prepare only fixed-function variants, independently of the replay list.
        pub fn prepare_pipelines(&mut self, format: alchemii_gfx::Format, mode: PipelineMode) {
            match mode {
                PipelineMode::Background => self.enable_general(true),
                PipelineMode::General => self.force_general_pipelines(),
                PipelineMode::Specialized => {}
            }
            self.blit
                .prepare_pipelines(&self.gfx, self.depth.sample_count(), format);
        }

        pub(crate) fn replay(&mut self, plan: &Plan) -> bool {
            let Some(general) = &mut self.general else {
                return false;
            };
            if let Some(jobs) = &mut general.jobs {
                jobs.request(plan, &self.pipelines);
            }
            true
        }

        /// A small, bounded amount of submission work between fields. Neither
        /// the draw path nor the next field awaits a compilation promise.
        pub fn service_pipelines(&mut self) {
            let Some(jobs) = self.general.as_mut().and_then(|g| g.jobs.as_mut()) else {
                return;
            };
            for (key, depth, result) in jobs.finished.borrow_mut().drain(..) {
                jobs.active -= 1;
                if let Some(pipeline) = result {
                    jobs.pending[depth as usize].remove(&key);
                    let cache = if depth {
                        &mut self.pipelines
                    } else {
                        &mut self.depthless_pipelines
                    };
                    cache.insert(key, pipeline);
                }
                // On rejection leave the key marked pending. This avoids a
                // retry storm and keeps using the exact general path.
            }
            for _ in 0..4 {
                if jobs.active >= 8 {
                    break;
                }
                let Some((pipeline, depth)) = jobs.todo.pop_front() else {
                    break;
                };
                let (key, output, aniso) = pipeline.shader();
                let samples = self.depth.sample_count();
                let module = *self
                    .shaders
                    .entry((key.clone(), output, aniso))
                    .or_insert_with(|| {
                        self.stats.shaders += 1;
                        pipeline.module(&self.gfx, samples > 1, false)
                    });
                let finished = jobs.finished.clone();
                jobs.active += 1;
                self.stats.pipelines += 1;
                let desc = pipeline.desc(module, samples, depth, false);
                self.gfx.create_pipeline_async(
                    &desc,
                    Box::new(move |settled| {
                        let result = (settled.status == Status::Ok)
                            .then_some(alchemii_gfx::Pipeline(settled.value));
                        finished.borrow_mut().push((pipeline, depth, result));
                    }),
                );
            }
        }
    }
}

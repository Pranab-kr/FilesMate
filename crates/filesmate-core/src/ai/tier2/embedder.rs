use crate::{
    ai::packs,
    config::AppPaths,
    domain::AppError,
    index::{DIM, Embedder},
};
use filesmate_worker_api::artifacts::Encoder;
use ort::{session::Session, value::Tensor};
use tokenizers::{Tokenizer, TruncationParams};

pub struct OnnxEmbedder {
    session: Session,
    tokenizer: Tokenizer,
    config: &'static Encoder,
    model: String,
}
fn error(e: impl std::fmt::Display) -> AppError {
    AppError::Internal(format!("embedding: {e}"))
}
impl OnnxEmbedder {
    pub fn open(paths: &AppPaths) -> Result<Self, AppError> {
        let p = packs::find(packs::BGE)?;
        let dir = packs::active(paths, p)
            .ok_or_else(|| AppError::ModelNotInstalled(p.pack_id.clone()))?;
        let bytes = |name: &str| p.artifact(name)?.read_verified(&dir.join(name));
        let mut tokenizer = Tokenizer::from_bytes(bytes("tokenizer.json")?).map_err(error)?;
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: 512,
                ..Default::default()
            }))
            .map_err(error)?;
        tokenizer.with_padding(None);
        let session = Session::builder()
            .map_err(error)?
            .with_intra_threads(2)
            .map_err(error)?
            .with_inter_threads(1)
            .map_err(error)?
            .commit_from_memory(&bytes("model.onnx")?)
            .map_err(error)?;
        Ok(Self {
            session,
            tokenizer,
            model: format!("{}@{}", p.pack_id, p.version),
            config: p
                .encoder
                .as_ref()
                .ok_or_else(|| error("missing encoder metadata"))?,
        })
    }
}
impl Embedder for OnnxEmbedder {
    fn model(&self) -> &str {
        &self.model
    }
    fn encode(&mut self, text: &str, query: bool) -> Result<Vec<f32>, AppError> {
        let prefix = if query {
            &self.config.query_prefix
        } else {
            &self.config.passage_prefix
        };
        let tokens = self
            .tokenizer
            .encode(format!("{prefix}{text}"), true)
            .map_err(error)?;
        let n = tokens.len();
        let tensor = |ids: &[u32]| {
            Tensor::from_array((
                [1, n],
                ids.iter().map(|v| i64::from(*v)).collect::<Vec<_>>(),
            ))
            .map_err(error)
        };
        let outputs = self
            .session
            .run(ort::inputs![
                tensor(tokens.get_ids())?,
                tensor(tokens.get_attention_mask())?,
                tensor(tokens.get_type_ids())?
            ])
            .map_err(error)?;
        let (_, data) = outputs[0].try_extract_tensor::<f32>().map_err(error)?;
        if data.len() != n * DIM || n == 0 {
            return Err(error("unexpected output shape"));
        }
        match self.config.pooling.as_str() {
            "cls" => Ok(data[..DIM].to_vec()),
            "mean" => {
                let mut v = vec![0.; DIM];
                for (row, mask) in data
                    .as_chunks::<DIM>()
                    .0
                    .iter()
                    .zip(tokens.get_attention_mask())
                {
                    if *mask != 0 {
                        for (x, y) in v.iter_mut().zip(row) {
                            *x += y;
                        }
                    }
                }
                // Division by count cancels under the index's L2 normalization.
                Ok(v)
            }
            _ => Err(error("unknown pooling mode")),
        }
    }
}

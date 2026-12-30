use euclid::{Box2D, Point2D, Size2D, Vector2D};

pub struct DocumentSpace;

pub type DocumentVector = Vector2D<i32, DocumentSpace>;

pub type DocumentPoint = Point2D<f64, DocumentSpace>;

pub type DocumentSize = Size2D<u32, DocumentSpace>;

pub struct LayerSpace;

pub type LayerPoint = Point2D<i32, LayerSpace>;

pub type LayerBox = Box2D<i32, LayerSpace>;

pub struct TileGridSpace;

pub type TileGridPoint = Point2D<i32, TileGridSpace>;

pub type TileGridBox = Box2D<i32, TileGridSpace>;

pub struct ProjectionTileSpace;

pub type ProjectionTilePoint = Point2D<i32, ProjectionTileSpace>;
